use std::{
    path::Path,
    process::{Command, ExitCode},
};

use {
    super::refuse_dirty,
    crate::util::{
        deploy::{self, Answer, Outcome},
        generation::Activation,
        git, lock,
        terminal::{Interrupts, can_confirm, can_elevate, done, hold_stops, note, step, stopped},
    },
    git2::Repository,
};

/// the one file an update has any business writing
const FLAKE_LOCK: &str = "flake.lock";

pub(in crate::cli) fn upgrade(
    flake: &str,
    asked: Option<Activation>,
    answer: &Answer,
) -> anyhow::Result<ExitCode> {
    // asked at the end but answered for here: an update runs to a rebuild,
    // the rebuild stops to be confirmed, and there is nothing to be gained
    // from locking new inputs in and committing them on the way to a
    // question nobody is there to answer, or a prompt nobody is there to see
    if !can_confirm(*answer != Answer::Ask) || !can_elevate(*answer != Answer::DryRun) {
        return Ok(ExitCode::FAILURE);
    }

    // anything written from here is undone on the way out, closing the
    // terminal on it included
    hold_stops()?;

    let repo = Repository::open(flake)?;
    let workdir = git::workdir(&repo, flake);
    let paths = git::changed_paths(&repo)?;

    if !paths.is_empty() {
        refuse_dirty(
            "cannot upgrade on a dirty working directory",
            workdir,
            &paths,
        );
        return Ok(ExitCode::FAILURE);
    }

    // a commit is deployed once per machine, each on its own schedule, so
    // the host it was deployed on is what tells the notes apart; and what the
    // catch up brings in is said of whether it can change this host
    let host = hostname::get()?.to_string_lossy().into_owned();
    let caught_from = repo.head()?.target();
    let dry_run = *answer == Answer::DryRun;
    // what a confirmed dry run built is an update of where it started, and
    // nothing else
    let matches = |kept: &git::DryRun| git::changes_only(&repo, kept.base, kept.built, FLAKE_LOCK);
    let Some((base, kept)) = super::start(&repo, workdir, &host, answer, &matches)? else {
        return Ok(ExitCode::FAILURE);
    };

    // a dry run updates, commits and builds in a checkout of its own, of the
    // commit the upgrade would be made from, and leaves this one as it is
    let scratch = super::scratch(dry_run, workdir, base)?;
    let (repo, workdir) = scratch
        .as_ref()
        .map_or((&repo, workdir), |(scratch, repo)| (repo, scratch.path()));

    let lock_path = Path::new(workdir).join(FLAKE_LOCK);
    let before = std::fs::read_to_string(&lock_path)?;

    // nix has already said what went wrong, in its own words, on the way
    // through: repeating it here would only bury it. What it may have
    // written before it stopped is another matter, and goes back the way
    // everything else this command writes goes back
    if !update(repo, workdir, &lock_path, kept.as_ref())? {
        git::undo(repo, &repo.head()?.peel_to_commit()?, FLAKE_LOCK)?;

        stopped(
            "the flake inputs were not updated",
            "the lock file is back as it was found",
        );

        return Ok(ExitCode::FAILURE);
    }

    // the tree was clean going in, so a lock file nix left untouched is
    // one it found nothing newer for
    if !repo.status_file(Path::new(FLAKE_LOCK))?.is_wt_modified() {
        // what the catch up brought in is deployed all the same, as a
        // deployment on the same clean tree would deploy it
        if repo.head()?.target() != caught_from {
            note("flake inputs are already current; deploying anyway");
            return super::deploy::deploy_clean(repo, workdir, &host, asked, answer);
        }

        done("flake inputs are already current");

        return Ok(ExitCode::SUCCESS);
    }

    let summary = lock::summarise(&before, &std::fs::read_to_string(&lock_path)?)?;
    let subject = format!("build({FLAKE_LOCK}): update");
    let commit_content = if summary.is_empty() {
        subject
    } else {
        format!("{subject}\n\n{summary}")
    };

    // settled ahead of the commit rather than after it, as the host is
    // above: the signature the note is written with failing would otherwise
    // stop us with the lock file already committed and nothing yet built
    // from it
    repo.signature()?;

    step("committing the lock file");

    let old_head = repo.head()?.peel_to_commit()?;

    // git has said what went wrong on its way out, and what it leaves
    // standing is an update nothing was built from. It goes back whole
    // rather than being left: an update either arrives at a deployed system
    // or leaves nothing behind, which is the refusal at the top of this
    // function read from the other end -- a lock file left modified would
    // meet the next run as dirt it will not start on, and one nobody asked
    // for is a poor thing to be sent to clean up by hand. It goes back to
    // the head we came in on rather than to the current one, so that a
    // commit git managed to make before failing goes with it
    if !git::commit(workdir, &commit_content, &[FLAKE_LOCK])? {
        git::undo(repo, &old_head, FLAKE_LOCK)?;

        stopped(
            "could not commit the lock file",
            "the flake inputs are restored",
        );

        return Ok(ExitCode::FAILURE);
    }

    // from here to the end, a ctrl-c is for whichever program has the
    // terminal, and we stay to put things back after it
    let _interrupts = Interrupts::held()?;
    let commit = repo.head()?.peel_to_commit()?;

    // a deployment that never happened, for whatever reason, takes the
    // commit standing behind it along with it, for the same reason the
    // failed commit above takes the update with it
    let headline = match deploy::deploy(repo, workdir, &host, asked, answer, &mut |_| Ok(true)) {
        Ok(Outcome::Deployed(deployment)) => {
            deployment.record(repo, workdir, commit.id());
            return Ok(ExitCode::SUCCESS);
        }
        // the scratch checkout goes on the way out; its commit is kept, for
        // the upgrade that confirms it to take the lock file from
        Ok(Outcome::Previewed(hash)) => {
            let built = commit.id();
            git::keep_dry_run(repo, &hash, &git::DryRun { base, built })?;
            return Ok(ExitCode::SUCCESS);
        }
        Ok(Outcome::NotDeployed(headline)) => headline.to_owned(),
        Err(e) => format!("{e:#}"),
    };

    if dry_run {
        stopped(&headline, "nothing is changed");
        return Ok(ExitCode::FAILURE);
    }

    git::undo(repo, &old_head, FLAKE_LOCK)?;

    stopped(
        &headline,
        "the commit is undone and the flake inputs restored",
    );

    Ok(ExitCode::FAILURE)
}

/// writes the updated lock file to `lock_path`, from nix, or from the dry run
/// `kept` where the upgrade confirms one, saying whether it was written
///
/// A confirmed dry run already has the update it built, and updating again
/// could only lock newer inputs than it looked at. Its lock file is written
/// to the work tree and not staged, as nix would leave it; where it has none,
/// having found nothing newer, the lock file is left as it is.
fn update(
    repo: &Repository,
    workdir: &str,
    lock_path: &Path,
    kept: Option<&git::DryRun>,
) -> anyhow::Result<bool> {
    if let Some(kept) = kept {
        step("taking the flake inputs from the dry run");

        if kept.built != kept.base {
            let tree = repo.find_commit(kept.built)?.tree()?;
            let entry = tree.get_path(Path::new(FLAKE_LOCK))?;
            std::fs::write(lock_path, repo.find_blob(entry.id())?.content())?;
        }
        return Ok(true);
    }

    step("updating flake inputs");

    // nix writes to the terminal as it would on its own, progress bar and
    // all: nothing is read back from it, the summary coming from the lock
    // file instead. It shares our terminal, so a ctrl-c reaches it and us
    // both; ours is held, to be here to put the lock file back after it
    let _interrupts = Interrupts::held()?;
    let status = Command::new("nix")
        .args(["flake", "update", "--flake", workdir])
        .status()?;

    Ok(status.success())
}
