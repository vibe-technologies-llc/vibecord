mod cli;
#[cfg(windows)]
mod console;
mod error;
mod gui;
mod installation;
mod state;
mod worker;

use std::process::ExitCode;

use clap::{Parser, Subcommand};
use vibecord_update::Commit;

use crate::error::{InstallerError, describe};

#[derive(Parser)]
#[command(
    name = "vibecord-installer",
    version,
    about = "Download, build for this machine and install the newest vibecord"
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    #[command(about = "Open the installer window (the default)")]
    Gui {
        #[cfg(windows)]
        #[arg(long, hide = true)]
        windowless: bool,
    },
    #[command(about = "Build and install vibecord from the terminal")]
    Install {
        #[arg(
            long,
            value_name = "SHA",
            value_parser = Commit::parse,
            help = "Install this commit, given in full, instead of the newest one that passed CI"
        )]
        commit: Option<Commit>,
    },
    #[command(
        about = "Build and install the version the installed one replaced, and leave that one out of automatic updates"
    )]
    Back,
    #[command(about = "Show the installed and the newest version")]
    Check,
    #[command(about = "Remove the installed vibecord and the build files")]
    Uninstall,
}

fn run(command: Command) -> Result<(), InstallerError> {
    match command {
        #[cfg(windows)]
        Command::Gui { windowless } => {
            if !windowless && console::relaunched_without_console()? {
                return Ok(());
            }

            gui::run()
        }

        #[cfg(not(windows))]
        Command::Gui {} => gui::run(),

        Command::Install { commit } => cli::install(commit),
        Command::Back => cli::back(),
        Command::Check => cli::check(),
        Command::Uninstall => cli::uninstall(),
    }
}

fn main() -> ExitCode {
    let command = Cli::parse().command.unwrap_or(Command::Gui {
        #[cfg(windows)]
        windowless: false,
    });

    match run(command) {
        Ok(()) => ExitCode::SUCCESS,

        Err(error) => {
            eprintln!("{}", describe(&error));
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use clap::CommandFactory;

    use super::*;

    #[test]
    fn the_command_line_is_consistent_and_takes_only_full_commits() {
        let parse = |args: &[&str]| Cli::try_parse_from(args);

        Cli::command().debug_assert();

        assert!(parse(&["vibecord-installer"]).unwrap().command.is_none());
        assert!(parse(&["vibecord-installer", "install", "--commit", "00ce82b"]).is_err());
        assert!(
            parse(&[
                "vibecord-installer",
                "install",
                "--commit",
                "00ce82b736004d8803ce5242e102b133b9ff665c"
            ])
            .is_ok()
        );
    }
}
