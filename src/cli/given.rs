//! answers given up front, for a run with nobody at a terminal to ask

use std::{
    io::Read as _,
    path::{Path, PathBuf},
};

use crate::util::message::tidied;

/// the answer to the question a deployment stops on
#[derive(clap::Args, Debug)]
pub(super) struct Yes {
    /// Activate without asking first, as answering yes would
    #[arg(short, long)]
    yes: bool,
}

impl Yes {
    pub(super) const fn given(&self) -> bool {
        self.yes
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
