//! the repository, as the commands have occasion to read and write it

use std::{
    collections::{BTreeSet, HashSet},
    io::Write as _,
    path::Path,
    process::Command,
};

use {
    crate::util::{
        scope::{HOSTS, Scope},
        terminal::Interrupts,
    },
    git2::{Commit, Oid, Repository, ResetType, StatusOptions, build::CheckoutBuilder},
};

/// every path the repository has a change against, in the order git reports them
///
/// renames and copies move a file, so both endpoints belong to the change, and
/// a path arrived at both ways is listed once. Untracked files are no part of
/// it: nix never copies them into the store, so a flake builds the same with
/// them there as without, and a command that stops for a dirty tree has no
/// business stopping for those.
pub fn changed_paths(repo: &Repository) -> anyhow::Result<Vec<String>> {
    paths(repo, true)
}

/// every path the next commit would change, in the order git reports them
///
/// what [`changed_paths`] reports, less what has not been staged: a hook runs
/// on the commit being made, and a change still in the work tree is no part of
/// it.
pub fn staged_paths(repo: &Repository) -> anyhow::Result<Vec<String>> {
    paths(repo, false)
}

/// the names of the hosts, being the directories under `hosts/` in the index
///
/// the index rather than the work tree or head, so that a host the commit
/// being made adds is a host already, and one it removes is no longer one.
pub fn hosts(repo: &Repository) -> anyhow::Result<BTreeSet<String>> {
    let prefix = format!("{HOSTS}/");

    Ok(repo
        .index()?
        .iter()
        .filter_map(|entry| {
            let path = String::from_utf8(entry.path).ok()?;
            let (host, _) = path.strip_prefix(&prefix)?.split_once('/')?;

            Some(host.to_owned())
        })
        .collect())
}

fn paths(repo: &Repository, unstaged: bool) -> anyhow::Result<Vec<String>> {
    let mut options = StatusOptions::new();
    options
        .include_untracked(false)
        .include_ignored(false)
        .renames_head_to_index(true)
        .renames_index_to_workdir(unstaged);

    let mut seen = HashSet::new();
    let mut paths = vec![];

    for entry in repo.statuses(Some(&mut options))?.iter() {
        let deltas = [
            entry.head_to_index(),
            entry.index_to_workdir().filter(|_| unstaged),
        ];
        let files = deltas
            .iter()
            .flatten()
            .flat_map(|delta| [delta.new_file(), delta.old_file()]);

        for path in files.filter_map(|file| file.path().and_then(Path::to_str)) {
            if seen.insert(path.to_owned()) {
                paths.push(path.to_owned());
            }
        }
    }

    Ok(paths)
}

/// where the repository keeps its files, which is what the paths git reports
/// are relative to
///
/// `flake` stands in for a repository with no work tree to speak of, being
/// where the command was pointed and the best that can be said of it.
pub fn workdir<'a>(repo: &'a Repository, flake: &'a str) -> &'a str {
    repo.workdir().and_then(Path::to_str).unwrap_or(flake)
}

/// commits `paths` on `flake` with `message`, or what is staged where there
/// are none, saying whether git took it
///
/// Files are named as pathspecs rather than staged first, so what goes in is
/// what the caller means to commit and nothing that happens to be sitting in
/// the index beside it. The repository's hooks are skipped: they are written
/// for what a person edits and the message they write for it, and a file a
/// program regenerates is not the one, nor a placeholder the other. Changes a
/// person made have had the pre-commit hook run on them by [`hook`] instead.
///
/// git is given our terminal as it stands rather than a pty, having something
/// of its own to ask for on the way -- a passphrase for the key it signs with
/// -- and asking it wherever it finds a terminal to ask on. That makes the two
/// of us one foreground process group, and a ctrl-c answered into that prompt
/// arrives at both, which is what the interrupts are held against.
pub fn commit(flake: &str, message: &str, paths: &[&str]) -> anyhow::Result<bool> {
    let _interrupts = Interrupts::held()?;

    let status = Command::new("git")
        .arg("-C")
        .arg(flake)
        .args(["commit", "--no-verify", "--message", message, "--"])
        .args(paths)
        .status()?;

    Ok(status.success())
}

/// stages every change to a tracked file, as `git add --update` does,
/// handing back the index as it stood before, for [`restore`]
///
/// untracked files are left out, as [`changed_paths`] leaves them out.
pub fn stage_tracked(repo: &Repository) -> anyhow::Result<Oid> {
    let mut index = repo.index()?;
    let before = index.write_tree()?;

    index.update_all(["*"], None)?;
    index.write()?;

    Ok(before)
}

/// runs the repository's `name` hook on `flake`, as git would on its way to a
/// commit, saying whether it passed; a repository without one passes
///
/// On the terminal, for it to say what it found as it would have.
pub fn hook(flake: &str, name: &str) -> anyhow::Result<bool> {
    let _interrupts = Interrupts::held()?;

    let status = run_hook(flake, name)?.status()?;

    Ok(status.success())
}

/// `git hook run` for the repository's `name` hook, in the flake's dev shell
/// where the repository has that hook
///
/// the hooks run commands the dev shell puts on PATH, which the shell rbld is
/// started from need not have: away from the repository, where nothing has
/// loaded the dev shell, they are not found. A repository without the hook
/// gets plain git, which passes it, so that a flake without hooks is not asked
/// for a dev shell either.
fn run_hook(flake: &str, name: &str) -> anyhow::Result<Command> {
    let path = Command::new("git")
        .arg("-C")
        .arg(flake)
        .args(["rev-parse", "--git-path"])
        .arg(format!("hooks/{name}"))
        .output()?;
    if !path.status.success() {
        anyhow::bail!(
            "git rev-parse --git-path: {}",
            String::from_utf8_lossy(&path.stderr).trim()
        );
    }
    // relative to the repository, as git -C reports it
    let path = Path::new(flake).join(String::from_utf8_lossy(&path.stdout).trim());

    let mut command = if path.is_file() {
        let mut nix = Command::new("nix");
        nix.args([
            "--option",
            "warn-dirty",
            "false",
            "develop",
            flake,
            "-c",
            "git",
        ]);
        nix
    } else {
        Command::new("git")
    };
    command
        .arg("-C")
        .arg(flake)
        .args(["hook", "run", "--ignore-missing", name]);

    Ok(command)
}

/// puts head back to `target` and the index back to `index`, as
/// [`stage_tracked`] found it, and leaves the work tree alone
///
/// the work tree is what a person changed, which [`stage_tracked`] and a
/// commit of the index only ever read; anything a hook rewrote in it is that
/// hook's doing, and left to be seen.
pub fn restore(repo: &Repository, target: &Commit<'_>, index: Oid) -> anyhow::Result<()> {
    repo.reset(target.as_object(), ResetType::Soft, None)?;

    let mut staged = repo.index()?;
    staged.read_tree(&repo.find_tree(index)?)?;
    staged.write()?;

    Ok(())
}

/// opens the editor git would open on `text`, handing back what is left in
/// it, or nothing where the editor fails, as quitting one without saving
/// does in some
///
/// The file is named as git names a commit message's, so an editor that knows
/// one knows the other and shows it as such, scissors line and all.
pub fn edit(flake: &str, text: &str) -> anyhow::Result<Option<String>> {
    let editor = Command::new("git")
        .arg("-C")
        .arg(flake)
        .args(["var", "GIT_EDITOR"])
        .output()?;
    if !editor.status.success() {
        anyhow::bail!(
            "git var GIT_EDITOR: {}",
            String::from_utf8_lossy(&editor.stderr).trim()
        );
    }
    let editor = String::from_utf8_lossy(&editor.stdout).trim().to_owned();

    let dir = tempfile::Builder::new().prefix("rbld-").tempdir()?;
    let path = dir.path().join("COMMIT_EDITMSG");
    std::fs::write(&path, text)?;

    // run through the shell, as git runs it, the editor being a command line
    // of its own and not only a program's name
    let status = Command::new("sh")
        .arg("-c")
        .arg(format!("{editor} \"$@\""))
        .arg(&editor)
        .arg(&path)
        .current_dir(flake)
        .status()?;

    if !status.success() {
        return Ok(None);
    }

    Ok(Some(std::fs::read_to_string(&path)?))
}

/// runs the repository's `commit-msg` hook on `message`, as git would on its
/// way to a commit, handing back the message as the hook leaves it where it
/// passes, which a hook may have added to, and nothing where it refuses; a
/// repository without one passes
///
/// On the terminal, for what it says to be seen as it would on a refused
/// commit, colours and all, before anything is asked about it.
pub fn check_message(flake: &str, message: &str) -> anyhow::Result<Option<String>> {
    let mut file = tempfile::Builder::new()
        .prefix("rbld-")
        .suffix(".txt")
        .tempfile()?;
    file.write_all(message.as_bytes())?;

    let status = run_hook(flake, "commit-msg")?
        .arg("--")
        .arg(file.path())
        .status()?;

    if !status.success() {
        return Ok(None);
    }

    Ok(Some(std::fs::read_to_string(file.path())?))
}

/// whether `commit` is on the upstream of the branch checked out, which is
/// to say pushed; a branch without one has nothing pushed to say so of
pub fn published(repo: &Repository, commit: Oid) -> anyhow::Result<bool> {
    let head = repo.head()?;
    if !head.is_branch() {
        return Ok(false);
    }
    let Ok(upstream) = git2::Branch::wrap(head).upstream() else {
        return Ok(false);
    };
    let Some(pushed) = upstream.get().target() else {
        return Ok(false);
    };

    Ok(pushed == commit || repo.graph_descendant_of(pushed, commit)?)
}

/// what head changes, file by file, as `git show --stat` has it
pub fn stat(flake: &str) -> anyhow::Result<String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(flake)
        .args(["show", "--stat", "--format=", "HEAD"])
        .output()?;

    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// gives head `message` and nothing else, its tree left as it is whatever is
/// staged, saying whether git took it
///
/// The message has been through the message hook by [`check_message`], and
/// the tree is the one head already had, so neither hook runs again.
pub fn reword(flake: &str, message: &str) -> anyhow::Result<bool> {
    let _interrupts = Interrupts::held()?;

    let mut file = tempfile::Builder::new()
        .prefix("rbld-")
        .suffix(".txt")
        .tempfile()?;
    file.write_all(message.as_bytes())?;

    let status = Command::new("git")
        .arg("-C")
        .arg(flake)
        .args([
            "commit",
            "--amend",
            "--only",
            "--no-verify",
            "--cleanup=verbatim",
            "--file",
        ])
        .arg(file.path())
        .status()?;

    Ok(status.success())
}

/// gives head `message`, as it stands, saying whether git took it
///
/// The hooks are skipped: the changes went through the pre-commit hook before
/// head was committed, and `message` through the message hook by
/// [`check_message`]. What is left to refuse it is signing it.
pub fn amend(flake: &str, message: &str) -> anyhow::Result<bool> {
    let _interrupts = Interrupts::held()?;

    let mut file = tempfile::Builder::new()
        .prefix("rbld-")
        .suffix(".txt")
        .tempfile()?;
    file.write_all(message.as_bytes())?;

    let status = Command::new("git")
        .arg("-C")
        .arg(flake)
        .args([
            "commit",
            "--amend",
            "--no-verify",
            "--cleanup=verbatim",
            "--file",
        ])
        .arg(file.path())
        .status()?;

    Ok(status.success())
}

/// puts head back to `target` and `path` back to what `target` has of it, and
/// puts nothing else back
///
/// A command that writes one file and commits it leaves behind one file and at
/// most one commit, which is all there is to take back: the reset moves head
/// off whatever commit is standing there, and the checkout fetches the file
/// back out of where head now points. Whether a commit was made is the reset's
/// business rather than the caller's, so a caller names the commit it means to
/// end up on and lets a ref write that lands where it started be a ref write.
///
/// The reset is soft because moving head is all it is wanted for. A hard one
/// would put the file back too, and then go on putting back whatever else it
/// found: the programs these commands run take as long as they take, and what
/// a person changed elsewhere in the tree while one of them was running is no
/// part of what there is to undo.
pub fn undo(repo: &Repository, target: &Commit<'_>, path: &str) -> anyhow::Result<()> {
    repo.reset(target.as_object(), ResetType::Soft, None)?;

    let mut checkout = CheckoutBuilder::new();
    checkout.force().path(path);
    repo.checkout_head(Some(&mut checkout))?;

    Ok(())
}

/// where head stands against the branch it follows, once that is fetched
pub enum CaughtUp {
    /// nothing came in: head follows no branch, or has everything the one it
    /// follows has, whether or not it has more besides
    Current,
    /// head was behind, and has been fast forwarded from `from` to `to`
    Forwarded {
        upstream: String,
        from: Oid,
        to: Oid,
    },
    /// head is behind, at `from`, and could be fast forwarded to `to`, but
    /// was asked to be left where it is
    Behind {
        upstream: String,
        from: Oid,
        to: Oid,
    },
    /// the remote could not be fetched from, as it cannot with no network;
    /// `why` is the first line of what git said, the one naming the cause,
    /// git's own advice after it being about access, which is seldom it
    Unfetched { remote: String, why: String },
    /// head and its upstream each have commits the other lacks
    Diverged {
        upstream: String,
        ahead: usize,
        behind: usize,
    },
    /// head is behind, but fast forwarding it would overwrite changes here
    Blocked { upstream: String, why: String },
}

/// fetches the remote the branch checked out follows, and fast forwards head
/// to it where head is only behind
///
/// Never more than a fast forward: where the two have diverged, a rebase
/// would make the commits here over, signed again and dated anew, and a merge
/// would be a commit nobody wrote, so that is left to be done by hand. A
/// fetch that fails is handed back rather than an error, for the caller to
/// ask about: a configuration that broke the network has to be deployable
/// without one.
///
/// `also` is a refspec to fetch along with the remote's own, given the remote:
/// what else the caller wants of it while it is being asked anyway, a fetch
/// being a round trip however much it brings.
///
/// Not `forward`, head is left where it is, and how far it could go is handed
/// back instead: a fetch only ever moves what the remote has, which is
/// nothing of anybody's here. Whether the fast forward would be blocked is
/// told as git tells it, by a change here to a file it would change.
pub fn catch_up(
    repo: &Repository,
    workdir: &str,
    also: &dyn Fn(&str) -> String,
    forward: bool,
) -> anyhow::Result<CaughtUp> {
    let head = repo.head()?;
    let Some(branch) = head.name().ok().filter(|_| head.is_branch()) else {
        return Ok(CaughtUp::Current);
    };
    let Some(remote) = repo
        .branch_upstream_remote(branch)
        .ok()
        .and_then(|remote| remote.as_str().ok().map(str::to_owned))
    else {
        return Ok(CaughtUp::Current);
    };

    let fetched = {
        let _interrupts = Interrupts::held()?;
        Command::new("git")
            .arg("-C")
            .arg(workdir)
            // one more value for the remote's refspecs, beside the ones it is
            // set up with, which naming a refspec to fetch would replace
            .arg("-c")
            .arg(format!("remote.{remote}.fetch={}", also(&remote)))
            .args(["fetch", "--quiet", &remote])
            .output()?
    };
    if !fetched.status.success() {
        return Ok(CaughtUp::Unfetched {
            remote,
            why: String::from_utf8_lossy(&fetched.stderr)
                .lines()
                .map(str::trim)
                .find(|line| !line.is_empty())
                .unwrap_or_default()
                .to_owned(),
        });
    }

    // read again: the fetch has moved the upstream under the one read above
    let Ok(upstream) = git2::Branch::wrap(repo.head()?).upstream() else {
        return Ok(CaughtUp::Current);
    };
    let name = upstream.name()?.unwrap_or("upstream").to_owned();
    let (Some(ours), Some(theirs)) = (repo.head()?.target(), upstream.get().target()) else {
        return Ok(CaughtUp::Current);
    };
    let (ahead, behind) = repo.graph_ahead_behind(ours, theirs)?;

    if behind == 0 {
        return Ok(CaughtUp::Current);
    }
    if ahead > 0 {
        return Ok(CaughtUp::Diverged {
            upstream: name,
            ahead,
            behind,
        });
    }

    if !forward {
        let incoming = changed_between(repo, ours, theirs)?;
        let clashing: Vec<_> = changed_paths(repo)?
            .into_iter()
            .filter(|path| incoming.contains(path))
            .collect();
        if !clashing.is_empty() {
            return Ok(CaughtUp::Blocked {
                upstream: name,
                why: format!(
                    "the changes here to {} would be overwritten",
                    clashing.join(", ")
                ),
            });
        }

        return Ok(CaughtUp::Behind {
            upstream: name,
            from: ours,
            to: theirs,
        });
    }

    let merged = {
        let _interrupts = Interrupts::held()?;
        Command::new("git")
            .arg("-C")
            .arg(workdir)
            .args(["merge", "--ff-only", "--quiet"])
            .arg(theirs.to_string())
            .output()?
    };
    if !merged.status.success() {
        return Ok(CaughtUp::Blocked {
            upstream: name,
            why: String::from_utf8_lossy(&merged.stderr).trim().to_owned(),
        });
    }

    Ok(CaughtUp::Forwarded {
        upstream: name,
        from: ours,
        to: theirs,
    })
}

/// every path the tree of `to` has otherwise than the tree of `from`
fn changed_between(repo: &Repository, from: Oid, to: Oid) -> anyhow::Result<HashSet<String>> {
    let tree = |oid| repo.find_commit(oid).and_then(|commit| commit.tree());
    let diff = repo.diff_tree_to_tree(Some(&tree(from)?), Some(&tree(to)?), None)?;

    Ok(diff
        .deltas()
        .flat_map(|delta| [delta.old_file(), delta.new_file()])
        .filter_map(|file| file.path().and_then(Path::to_str).map(str::to_owned))
        .collect())
}

/// a checkout of its own, in a directory of its own, that a dry run does
/// everything in that a deployment does in the one checked out, and that
/// goes, directory and all, once this does
///
/// Nothing is done to the checkout it is made from: the branch, the index and
/// the work tree are as they were found, and a commit made here is on no
/// branch, to be collected as garbage. What it shares is what every checkout
/// of the repository does, its objects and refs, the notes among them.
pub struct Scratch {
    /// the checkout this was made from, which keeps the record of it
    from: String,
    /// where it is, under a directory that goes with it
    path: String,
    _dir: tempfile::TempDir,
}

impl Scratch {
    /// checks out `commit` on its own, with the changes `workdir` has to the
    /// files it tracks carried over and staged, as a deployment would stage
    /// them before committing
    ///
    /// They are carried as a patch against head, and the scratch checkout may
    /// be of a commit after it, so it is for the caller to have made sure, as
    /// [`catch_up`] does, that nothing between the two touches them.
    pub fn of(workdir: &str, commit: Oid) -> anyhow::Result<Self> {
        let dir = tempfile::Builder::new().prefix("rbld-").tempdir()?;
        let path = dir
            .path()
            .join("checkout")
            .to_str()
            .ok_or_else(|| anyhow::anyhow!("the scratch directory is not UTF-8"))?
            .to_owned();

        let added = Command::new("git")
            .arg("-C")
            .arg(workdir)
            .args(["worktree", "add", "--quiet", "--detach"])
            .arg(&path)
            .arg(commit.to_string())
            .output()?;
        if !added.status.success() {
            anyhow::bail!(
                "git worktree add: {}",
                String::from_utf8_lossy(&added.stderr).trim()
            );
        }

        // made before the changes are carried, so as to go again however
        // that turns out
        let scratch = Self {
            from: workdir.to_owned(),
            path,
            _dir: dir,
        };

        let changes = Command::new("git")
            .arg("-C")
            .arg(workdir)
            .args(["diff", "--binary", "HEAD"])
            .output()?;
        if !changes.status.success() {
            anyhow::bail!(
                "git diff: {}",
                String::from_utf8_lossy(&changes.stderr).trim()
            );
        }
        if changes.stdout.is_empty() {
            return Ok(scratch);
        }

        let mut apply = Command::new("git")
            .arg("-C")
            .arg(&scratch.path)
            .args(["apply", "--index", "--binary"])
            .stdin(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()?;
        apply
            .stdin
            .take()
            .ok_or_else(|| anyhow::anyhow!("git apply: no stdin"))?
            .write_all(&changes.stdout)?;
        let applied = apply.wait_with_output()?;
        if !applied.status.success() {
            anyhow::bail!(
                "git apply: {}",
                String::from_utf8_lossy(&applied.stderr).trim()
            );
        }

        Ok(scratch)
    }

    pub fn path(&self) -> &str {
        &self.path
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        // what is left of one that could not be removed is git's to prune,
        // its directory being gone with the temporary one around it
        let _ = Command::new("git")
            .arg("-C")
            .arg(&self.from)
            .args(["worktree", "remove", "--force"])
            .arg(&self.path)
            .output();
    }
}

/// where a dry run is kept, under the hash of the generation it built: one
/// ref for each of [`DryRun`]'s commits, which also keeps the commit it made
/// from being collected as garbage in the meantime
const DRY_RUNS: &str = "refs/rbld/dry-run/";

/// what a dry run built a generation from, kept for the deployment that
/// confirms it to start from the same place
pub struct DryRun {
    /// the commit it would have deployed on top of: head, or where head
    /// could be fast forwarded to
    pub base: Oid,
    /// the commit it built, made in its scratch checkout on top of `base`,
    /// or `base` itself where it had nothing to commit
    pub built: Oid,
}

/// keeps the dry run that built the generation of `hash`, in place of any
/// kept before: only the latest is ever confirmed
pub fn keep_dry_run(repo: &Repository, hash: &str, dry_run: &DryRun) -> anyhow::Result<()> {
    let kept: Vec<String> = repo
        .references()?
        .names()
        .filter_map(Result::ok)
        .filter(|name| name.starts_with(DRY_RUNS))
        .map(str::to_owned)
        .collect();
    for name in kept {
        repo.find_reference(&name)?.delete()?;
    }

    for (name, oid) in [("base", dry_run.base), ("built", dry_run.built)] {
        repo.reference(
            &format!("{DRY_RUNS}{hash}/{name}"),
            oid,
            true,
            "rbld: dry run",
        )?;
    }

    Ok(())
}

/// the dry run kept for the generation of `hash`, if one is
pub fn dry_run(repo: &Repository, hash: &str) -> Option<DryRun> {
    let commit = |name| repo.refname_to_id(&format!("{DRY_RUNS}{hash}/{name}")).ok();

    Some(DryRun {
        base: commit("base")?,
        built: commit("built")?,
    })
}

/// lets go of the dry run kept for the generation of `hash`, it having been
/// deployed; one already gone is nothing to report
pub fn forget_dry_run(repo: &Repository, hash: &str) {
    for name in ["base", "built"] {
        if let Ok(mut reference) = repo.find_reference(&format!("{DRY_RUNS}{hash}/{name}")) {
            let _ = reference.delete();
        }
    }
}

/// the tree the changes `workdir` has to the files it tracks would make on
/// top of `base`, as a dry run carries them over, worked out in an index of
/// its own and leaving the repository's alone
pub fn tree_with_changes(repo: &Repository, workdir: &str, base: Oid) -> anyhow::Result<Oid> {
    let dir = tempfile::Builder::new().prefix("rbld-").tempdir()?;
    let index = dir.path().join("index");
    let git = |args: &[&str]| -> anyhow::Result<String> {
        let output = Command::new("git")
            .arg("-C")
            .arg(workdir)
            .arg("--literal-pathspecs")
            .args(args)
            .env("GIT_INDEX_FILE", &index)
            .output()?;
        if !output.status.success() {
            anyhow::bail!(
                "git {}: {}",
                args.first().unwrap_or(&""),
                String::from_utf8_lossy(&output.stderr).trim()
            );
        }
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
    };

    git(&["read-tree", &base.to_string()])?;
    let paths = changed_paths(repo)?;
    if !paths.is_empty() {
        let mut add = vec!["add", "--all", "--"];
        add.extend(paths.iter().map(String::as_str));
        git(&add)?;
    }

    Ok(Oid::from_str(&git(&["write-tree"])?)?)
}

/// whether every path `built` changes from `base` is `path`, which is all
/// an update has any business changing
pub fn changes_only(repo: &Repository, base: Oid, built: Oid, path: &str) -> anyhow::Result<bool> {
    Ok(changed_between(repo, base, built)?
        .iter()
        .all(|changed| changed == path))
}

/// fast forwards head to `to`, a commit already here, with no fetch, saying
/// whether git did
pub fn fast_forward(workdir: &str, to: Oid) -> anyhow::Result<bool> {
    let _interrupts = Interrupts::held()?;

    let status = Command::new("git")
        .arg("-C")
        .arg(workdir)
        .args(["merge", "--ff-only", "--quiet"])
        .arg(to.to_string())
        .status()?;

    Ok(status.success())
}

/// a commit a catch up brought in
pub struct Incoming {
    /// abbreviated, as git would
    pub id: String,
    pub summary: String,
    /// the other host it touches, where it touches nothing but that host and
    /// so cannot change this one
    pub elsewhere: Option<String>,
}

/// the commits after `from` up to `to`, oldest first, each said of whether it
/// can change `host`
///
/// Only a commit to another host's part alone is said not to: a user's part
/// may be taken up by a host the user has no account on, as k takes up f's
/// features, so no other part can be ruled out by its path.
pub fn incoming(
    repo: &Repository,
    from: Oid,
    to: Oid,
    host: &str,
) -> anyhow::Result<Vec<Incoming>> {
    let hosts = hosts(repo)?;
    let mut walk = repo.revwalk()?;
    walk.push(to)?;
    walk.hide(from)?;
    walk.set_sorting(git2::Sort::TOPOLOGICAL | git2::Sort::REVERSE)?;

    let mut commits = vec![];
    for oid in walk {
        let commit = repo.find_commit(oid?)?;
        let parent = commit
            .parents()
            .next()
            .map(|parent| parent.tree())
            .transpose()?;
        let diff = repo.diff_tree_to_tree(parent.as_ref(), Some(&commit.tree()?), None)?;

        let mut scopes = BTreeSet::new();
        for delta in diff.deltas() {
            for file in [delta.old_file(), delta.new_file()] {
                if let Some(path) = file.path().and_then(Path::to_str) {
                    scopes.insert(Scope::of(path, &hosts));
                }
            }
        }
        let elsewhere = match scopes.iter().collect::<Vec<_>>()[..] {
            [Scope::Host(other)] if other != host => Some(other.clone()),
            _ => None,
        };

        commits.push(Incoming {
            id: commit
                .as_object()
                .short_id()?
                .as_str()
                .unwrap_or_default()
                .to_owned(),
            summary: commit
                .summary()
                .ok()
                .flatten()
                .unwrap_or_default()
                .to_owned(),
            elsewhere,
        });
    }

    Ok(commits)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// commits `files`, each a path and what it says, on top of head where
    /// there is one, moving head to it
    fn commit(repo: &Repository, files: &[(&str, &str)]) -> Oid {
        let workdir = repo.workdir().expect("workdir");
        let mut index = repo.index().expect("index");
        for (path, text) in files {
            std::fs::write(workdir.join(path), text).expect("file");
            index.add_path(Path::new(path)).expect("add");
        }
        let tree = repo
            .find_tree(index.write_tree().expect("tree"))
            .expect("tree");
        let signature = git2::Signature::now("rbld", "rbld@localhost").expect("signature");
        let parent = repo.head().ok().and_then(|head| head.peel_to_commit().ok());

        repo.commit(
            Some("HEAD"),
            &signature,
            &signature,
            "commit",
            &tree,
            &parent.iter().collect::<Vec<_>>(),
        )
        .expect("commit")
    }

    #[test]
    fn only_the_latest_dry_run_is_kept_until_it_is_deployed() {
        let tmp = tempfile::tempdir().expect("tmp");
        let repo = Repository::init(tmp.path()).expect("repo");
        let base = commit(&repo, &[("flake.nix", "a")]);
        let built = commit(&repo, &[("flake.nix", "b")]);

        keep_dry_run(&repo, "first", &DryRun { base, built: base }).expect("keep");
        keep_dry_run(&repo, "second", &DryRun { base, built }).expect("keep");

        assert!(dry_run(&repo, "first").is_none());
        let kept = dry_run(&repo, "second").expect("kept");
        assert_eq!((kept.base, kept.built), (base, built));

        forget_dry_run(&repo, "second");
        assert!(dry_run(&repo, "second").is_none());
    }

    #[test]
    fn an_update_changes_the_lock_file_alone() {
        let tmp = tempfile::tempdir().expect("tmp");
        let repo = Repository::init(tmp.path()).expect("repo");
        let base = commit(&repo, &[("flake.nix", "a"), ("flake.lock", "1")]);
        let updated = commit(&repo, &[("flake.lock", "2")]);
        let edited = commit(&repo, &[("flake.nix", "b")]);

        assert!(changes_only(&repo, base, base, "flake.lock").expect("diff"));
        assert!(changes_only(&repo, base, updated, "flake.lock").expect("diff"));
        assert!(!changes_only(&repo, base, edited, "flake.lock").expect("diff"));
    }
}
