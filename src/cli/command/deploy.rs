use std::process::ExitCode;

use {
    super::refuse_split,
    crate::util::{
        deploy::{self, Answer, Outcome},
        generation::Activation,
        git,
        message::{self, For, GaveUp, PLACEHOLDER},
        scope::{self, Scope},
        terminal::{
            Interrupts, can_confirm, can_elevate, hold_stops, refuse_because, step, stopped, warn,
        },
    },
    git2::{Commit, Oid, Repository},
};

/// deploys the commit checked out, or the changes on top of it
///
/// What is deployed is what a note can be written on, and that is a commit, so
/// changes are committed first, under a placeholder message. The message is
/// asked for once the build shows what moves and the answer is yes, and taken
/// only once the message hook takes it, before anything is activated: a
/// deployment either goes ahead with a message the hooks take, or never
/// happens and takes the commit with it.
///
/// A message is given up by emptying it, or by leaving it as it was offered,
/// as on quitting the editor without saving.
///
/// A message `given` is committed under from the first, once the message hook
/// takes it, and there is nothing to write later; one the hook refuses stops
/// the deployment before anything is committed.
pub(in crate::cli) fn deploy(
    flake: &str,
    asked: Option<Activation>,
    answer: &Answer,
    given: Option<&str>,
) -> anyhow::Result<ExitCode> {
    // the deployment stops to be confirmed and then to be elevated, so there
    // is no starting one with nobody to confirm it, or to see the prompt
    if !can_confirm(*answer != Answer::Ask) || !can_elevate(*answer != Answer::DryRun) {
        return Ok(ExitCode::FAILURE);
    }

    // anything written from here is undone on the way out, closing the
    // terminal on it included
    hold_stops()?;

    let repo = Repository::open(flake)?;
    let workdir = git::workdir(&repo, flake);
    let host = hostname::get()?.to_string_lossy().into_owned();

    // refused as git refuses a commit of nothing, rather than gone past: a
    // message given for changes there are none of is a mistake about what
    // is being deployed. Known here, ahead of the catch up, which only ever
    // fast forwards over changes it leaves as they are
    if given.is_some() && git::changed_paths(&repo)?.is_empty() {
        refuse_because(
            "nothing to commit under the message given",
            "the working directory is clean; leave out -m and -F to deploy the commit checked out",
        );
        return Ok(ExitCode::FAILURE);
    }

    let dry_run = *answer == Answer::DryRun;
    // what a confirmed dry run built is what these changes make on top of
    // where it started, and nothing else
    let matches = |kept: &git::DryRun| -> anyhow::Result<bool> {
        Ok(git::tree_with_changes(&repo, workdir, kept.base)?
            == repo.find_commit(kept.built)?.tree_id())
    };
    let Some((base, _)) = super::start(&repo, workdir, &host, answer, &matches)? else {
        return Ok(ExitCode::FAILURE);
    };

    // a dry run does all that follows in a checkout of its own, of the commit
    // the deployment would be made from, and leaves this one as it is
    let scratch = super::scratch(dry_run, workdir, base)?;
    let (repo, workdir) = scratch
        .as_ref()
        .map_or((&repo, workdir), |(scratch, repo)| (repo, scratch.path()));

    let paths = git::changed_paths(repo)?;

    if paths.is_empty() {
        return deploy_clean(repo, workdir, &host, asked, answer);
    }

    let Some(scope) = one_scope(paths, &git::hosts(repo)?, workdir, &host) else {
        return Ok(ExitCode::FAILURE);
    };

    let Some(Committed {
        old_head,
        old_index,
        given,
    }) = commit(repo, workdir, &scope, given, dry_run)?
    else {
        return Ok(ExitCode::FAILURE);
    };

    // from here to the end, a ctrl-c is for whichever program has the
    // terminal, and we stay to put things back after it
    let _interrupts = Interrupts::held()?;

    // a message kept from a switch that did not go through is written
    // from, rather than written again; one given has no use for it
    let kept = given
        .is_none()
        .then(|| message::kept(repo, For::Deploy))
        .flatten();
    let start = kept.clone().unwrap_or_else(|| placeholder(&scope));
    let mut message = None;
    let mut gave_up = None;
    let outcome = deploy::deploy(repo, workdir, &host, asked, answer, &mut |moved| {
        // the commit has its message already
        if given.is_some() {
            return Ok(true);
        }
        let moved = moved.trim();
        match message::write(workdir, &start, moved, "undo the commit", kept.is_some())? {
            Ok(written) => message = Some(written),
            Err(why) => gave_up = Some(why),
        }
        Ok(message.is_some())
    });

    let headline = match outcome {
        // the scratch checkout goes on the way out; its commit is kept, for
        // the deployment that confirms it to be checked against
        Ok(Outcome::Previewed(hash)) => {
            let built = repo.head()?.peel_to_commit()?.id();
            git::keep_dry_run(repo, &hash, &git::DryRun { base, built })?;
            return Ok(ExitCode::SUCCESS);
        }
        // committed under the message given, there is nothing to amend; what
        // was kept is for the changes, which are deployed now all the same
        Ok(Outcome::Deployed(deployment)) if given.is_some() => {
            message::forget(repo, For::Deploy);

            deployment.record(repo, workdir, repo.head()?.peel_to_commit()?.id());
            return Ok(ExitCode::SUCCESS);
        }
        Ok(Outcome::Deployed(deployment)) => {
            // every deployment that gets here was given a message first
            let message = message.unwrap_or_else(|| placeholder(&scope));

            if git::amend(workdir, &message)? {
                message::forget(repo, For::Deploy);
            } else {
                let kept = message::keep(repo, For::Deploy, &message)?;
                warn(&format!(
                    "git refused the message, so the commit keeps its placeholder; amend with `git commit --amend --file {kept}`"
                ));
            }

            let commit = repo.head()?.peel_to_commit()?;
            deployment.record(repo, workdir, commit.id());
            return Ok(ExitCode::SUCCESS);
        }
        // a message given up says how, rather than only that it was; one
        // emptied is let go of, kept or not
        Ok(Outcome::NotDeployed(headline)) => {
            if gave_up == Some(GaveUp::Emptied) {
                message::forget(repo, For::Deploy);
            }
            gave_up.map_or(headline, GaveUp::why).to_owned()
        }
        Err(e) => format!("{e:#}"),
    };

    if dry_run {
        stopped(&headline, "nothing is changed");
    } else {
        undo(repo, &old_head, old_index, &headline, message.as_deref())?;
    }
    Ok(ExitCode::FAILURE)
}

/// the one scope `paths` are in, or nothing where they are not in one that
/// can be deployed on `host`, saying why
fn one_scope(
    paths: Vec<String>,
    hosts: &std::collections::BTreeSet<String>,
    workdir: &str,
    host: &str,
) -> Option<Scope> {
    let scopes = scope::group(paths, hosts);

    // a commit is about one part of the configuration, as the hook has it,
    // and this one would be no different
    let Some(scope) = scopes.keys().next().filter(|_| scopes.len() == 1) else {
        refuse_split(
            &format!(
                "cannot deploy changes spanning {} scopes; commit them one scope at a time",
                scopes.len()
            ),
            workdir,
            &scopes,
        );
        return None;
    };

    // another host's configuration is never built here, so deploying it
    // here would say nothing of it
    if let Scope::Host(other) = scope
        && other != host
    {
        refuse_because(
            &format!("cannot deploy changes to {other} on {host}"),
            &format!("deploy them on {other} instead"),
        );
        return None;
    }

    Some(scope.clone())
}

/// the changes, committed, with what to put back should their deployment not
/// go through
struct Committed<'repo> {
    old_head: Commit<'repo>,
    old_index: Oid,
    /// the message given, as the message hook left it, which the commit is
    /// under already; nothing where the commit is under a placeholder
    given: Option<String>,
}

/// commits the changes on top of what is checked out, once the hooks take
/// them, under the message given or else a placeholder; nothing where a hook
/// or git refuses, with everything put back and why said
///
/// In a dry run's `scratch` checkout, what the pre-commit hook fixes goes
/// with it, rather than being left to be seen.
fn commit<'repo>(
    repo: &'repo Repository,
    workdir: &str,
    scope: &Scope,
    given: Option<&str>,
    scratch: bool,
) -> anyhow::Result<Option<Committed<'repo>>> {
    // settled ahead of the commit, as in an update: the note is written with
    // the signature, and either failing later would leave a commit nothing
    // was built from
    repo.signature()?;

    let old_head = repo.head()?.peel_to_commit()?;
    let old_index = git::stage_tracked(repo)?;

    // the hook is run here, on the changes, rather than on the commit, which
    // would run the message hook on a placeholder; the message hook has its
    // turn on the message that replaces it
    step("running the pre-commit hook");

    if !git::hook(workdir, "pre-commit")? {
        git::restore(repo, &old_head, old_index)?;
        stopped(
            "the pre-commit hook refused the changes",
            if scratch {
                "nothing is changed"
            } else {
                "nothing is committed, and what it fixed is left in the working directory"
            },
        );
        return Ok(None);
    }

    // a message given is checked before it is committed under, as git would
    // check it, there being nothing to write later
    let given = match given
        .map(|given| message::given(workdir, given))
        .transpose()?
    {
        None => None,
        Some(Ok(taken)) => Some(taken),
        Some(Err(why)) => {
            git::restore(repo, &old_head, old_index)?;
            stopped(why.why(), "nothing is committed");
            return Ok(None);
        }
    };

    step("committing the changes");

    let message = given.clone().unwrap_or_else(|| placeholder(scope));
    if !git::commit(workdir, &message, &[])? {
        git::restore(repo, &old_head, old_index)?;
        stopped("could not commit the changes", "the changes are restored");
        return Ok(None);
    }

    Ok(Some(Committed {
        old_head,
        old_index,
        given,
    }))
}

/// puts the commit and the index back as they were found, saying why
/// under `headline`, and keeps `message` where one was written for nothing,
/// so as not to be written again
fn undo(
    repo: &Repository,
    old_head: &Commit<'_>,
    old_index: Oid,
    headline: &str,
    message: Option<&str>,
) -> anyhow::Result<()> {
    git::restore(repo, old_head, old_index)?;
    let undone = "the commit is undone and the changes restored";
    match message {
        Some(message) => {
            message::keep(repo, For::Deploy, message)?;
            stopped(
                headline,
                &format!("{undone}; the message is kept for next time"),
            );
        }
        None => stopped(headline, undone),
    }

    Ok(())
}

pub(super) fn deploy_clean(
    repo: &Repository,
    workdir: &str,
    host: &str,
    asked: Option<Activation>,
    answer: &Answer,
) -> anyhow::Result<ExitCode> {
    let commit = repo.head()?.peel_to_commit()?;

    // a ctrl-c is for whichever program has the terminal, and we stay to say
    // what became of it
    let _interrupts = Interrupts::held()?;

    match deploy::deploy(repo, workdir, host, asked, answer, &mut |_| Ok(true))? {
        Outcome::Deployed(deployment) => {
            deployment.record(repo, workdir, commit.id());
            Ok(ExitCode::SUCCESS)
        }
        // nothing was committed, so what was built from is what was built
        Outcome::Previewed(hash) => {
            let head = commit.id();
            let kept = git::DryRun {
                base: head,
                built: head,
            };
            git::keep_dry_run(repo, &hash, &kept)?;
            Ok(ExitCode::SUCCESS)
        }
        Outcome::NotDeployed(headline) => {
            stopped(headline, "the system is as it was");
            Ok(ExitCode::FAILURE)
        }
    }
}

/// the message the changes are committed under until one is written: the
/// scope filled in where the part they are in names it, the rest left
fn placeholder(scope: &Scope) -> String {
    let named = scope
        .in_message()
        .map_or_else(|| format!("{PLACEHOLDER}scope"), str::to_owned);

    format!("{PLACEHOLDER}type({named}): {PLACEHOLDER}desc\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_placeholder_names_what_the_part_does() {
        assert_eq!(
            placeholder(&Scope::Host("fw16".into())),
            "FIXME_type(fw16): FIXME_desc\n"
        );
        assert_eq!(
            placeholder(&Scope::User("f".into())),
            "FIXME_type(f): FIXME_desc\n"
        );
        assert_eq!(
            placeholder(&Scope::FlakeLock),
            "FIXME_type(flake.lock): FIXME_desc\n"
        );
        assert_eq!(
            placeholder(&Scope::Nixos),
            "FIXME_type(FIXME_scope): FIXME_desc\n"
        );
        assert_eq!(
            placeholder(&Scope::Repo),
            "FIXME_type(FIXME_scope): FIXME_desc\n"
        );
    }
}
