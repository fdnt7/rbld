//! answers given up front, for a run with nobody at a terminal to ask

use std::{
    io::Read as _,
    path::{Path, PathBuf},
};

use crate::util::{deploy::Answer, message::tidied};

/// how many characters a store path's hash has
const HASH_LENGTH: usize = 32;
/// the characters nix writes a store path's hash in, its own base 32
const HASH_ALPHABET: &str = "0123456789abcdfghijklmnpqrsvwxyz";

/// the answer to the question a deployment stops on, given ahead of it
#[derive(clap::Args, Debug)]
#[group(multiple = false)]
pub(super) struct Answered {
    /// Activate without asking first, as answering yes would
    #[arg(short, long)]
    yes: bool,
    /// Activate without asking first, but only the generation a dry run built
    #[arg(long, value_name = "GENERATION", value_parser = generation)]
    confirm: Option<String>,
    /// Build and show what would change, then stop, changing nothing here
    #[arg(short = 'n', long)]
    dry_run: bool,
}

impl Answered {
    pub(super) fn answer(self) -> Answer {
        match (self.yes, self.confirm, self.dry_run) {
            (true, _, _) => Answer::Yes,
            (_, Some(hash), _) => Answer::Confirmed(hash),
            (_, _, true) => Answer::DryRun,
            _ => Answer::Ask,
        }
    }
}

/// the hash of a generation given by its store path, or by the hash alone,
/// as a dry run gives it
fn generation(value: &str) -> Result<String, String> {
    let name = value.strip_prefix("/nix/store/").unwrap_or(value);
    let hash = name.split_once('-').map_or(name, |(hash, _)| hash);

    if hash.len() == HASH_LENGTH && hash.chars().all(|c| HASH_ALPHABET.contains(c)) {
        Ok(hash.to_owned())
    } else {
        Err("not a store path, or the hash of one".to_owned())
    }
}

/// the commit message, given rather than written in the editor
#[derive(clap::Args, Debug)]
#[group(multiple = false)]
pub(super) struct Message {
    /// Use the given message rather than writing one in the editor
    #[arg(short, long, value_name = "MESSAGE")]
    message: Option<String>,
    /// Take the message from the given file, or from stdin for -
    #[arg(
        short = 'F',
        long,
        value_name = "FILE",
        value_hint = clap::ValueHint::FilePath
    )]
    file: Option<PathBuf>,
}

impl Message {
    /// the message given, as git keeps one given to `git commit`: trailing
    /// spaces and blank lines trimmed, comments and all left in; nothing where
    /// none was, and why not where one was given that cannot be used
    pub(super) fn read(self) -> Result<Option<String>, String> {
        let text = match (self.message, self.file) {
            (Some(message), _) => message,
            (None, Some(file)) => read(&file)
                .map_err(|e| format!("cannot read the message from {}: {e}", file.display()))?,
            (None, None) => return Ok(None),
        };

        let message = tidied(&text);
        if message.is_empty() {
            return Err("the message given is empty".to_owned());
        }

        Ok(Some(message))
    }
}

/// what `file` holds, stdin's being what - holds, as git has it
fn read(file: &Path) -> std::io::Result<String> {
    if file == Path::new("-") {
        let mut text = String::new();
        std::io::stdin().read_to_string(&mut text)?;
        return Ok(text);
    }

    std::fs::read_to_string(file)
}

#[cfg(test)]
mod tests {
    use super::*;

    const HASH: &str = "0123456789abcdfghijklmnpqrsvwxyz";

    #[test]
    fn a_generation_is_known_by_its_hash() {
        assert_eq!(generation(HASH).as_deref(), Ok(HASH));
        assert_eq!(
            generation(&format!("/nix/store/{HASH}-nixos-system-fw16-26.11")).as_deref(),
            Ok(HASH)
        );
        assert_eq!(
            generation(&format!("{HASH}-nixos-system-fw16")).as_deref(),
            Ok(HASH)
        );
    }

    #[test]
    fn anything_else_is_not_one() {
        // e, o, t and u are not in nix's alphabet
        for bad in [
            "",
            "abc",
            &HASH[1..],
            &format!("{HASH}0"),
            &HASH.replace('0', "e"),
        ] {
            assert!(generation(bad).is_err(), "{bad}");
        }
    }
}
