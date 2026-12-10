mod activation;
mod command;
mod flake;
mod given;

use {
    activation::Asked,
    clap::CommandFactory as _,
    command::{Command, check::CheckCommand},
    flake::Flake,
    given::{Answered, Message},
};

/// Deploy this host's NixOS configuration, committing and recording it
#[derive(clap::Parser)]
#[command(args_conflicts_with_subcommands = true)]
pub struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
    // what `rbld` alone takes, being `rbld deploy`
    #[command(flatten)]
    asked: Asked,
    #[command(flatten)]
    answered: Answered,
    #[command(flatten)]
    message: Message,
    #[command(flatten)]
    flake: Flake,
}

impl Cli {
    pub(super) fn run(self) -> anyhow::Result<std::process::ExitCode> {
        // before the flake is resolved, which as root it likely cannot be
        if !crate::util::terminal::not_root() {
            return Ok(std::process::ExitCode::FAILURE);
        }

        match self.command {
            None => command::deploy::deploy(
                &resolve(self.flake),
                self.asked.activation(),
                &self.answered.answer(),
                read(self.message, None).as_deref(),
            ),
            Some(Command::Deploy {
                asked,
                answered,
                message,
                flake,
            }) => command::deploy::deploy(
                &resolve(flake),
                asked.activation(),
                &answered.answer(),
                read(message, Some("deploy")).as_deref(),
            ),
            Some(Command::Upgrade {
                asked,
                answered,
                flake,
            }) => {
                command::upgrade::upgrade(&resolve(flake), asked.activation(), &answered.answer())
            }
            Some(Command::Reword { message, flake }) => {
                command::reword::reword(&resolve(flake), read(message, Some("reword")).as_deref())
            }
            Some(Command::Status { flake }) => command::status::status(&resolve(flake)),
            Some(Command::Check { command }) => match command {
                CheckCommand::Scope(flake) => command::check::scope::check_scope(&resolve(flake)),
            },
        }
    }
}

/// the flake a command was pointed at, or the error clap would have given had
/// the argument been required, which is what it amounts to when nothing else
/// names one
fn resolve(flake: Flake) -> String {
    flake.resolve().unwrap_or_else(|e| {
        Cli::command()
            .error(clap::error::ErrorKind::MissingRequiredArgument, e)
            .exit()
    })
}

/// the message given, or the error clap would have given had it checked the
/// message as it checks the arguments, which is what one that cannot be used
/// amounts to: it is read before anything is done, so as to be refused before
/// anything is. It is refused under the usage of `subcommand`, where it was
/// given to one, as clap would refuse it
fn read(message: Message, subcommand: Option<&str>) -> Option<String> {
    message.read().unwrap_or_else(|e| {
        let mut command = Cli::command();
        // built, for a subcommand to be named in its usage as it is invoked
        command.build();
        if let Some(found) = subcommand.and_then(|name| command.find_subcommand(name)) {
            command = found.clone();
        }

        command
            .error(clap::error::ErrorKind::ValueValidation, e)
            .exit()
    })
}
