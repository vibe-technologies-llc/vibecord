use std::{error::Error, io, path::PathBuf, process::ExitStatus};

use vibecord_update::UpdateError;

#[derive(Debug, thiserror::Error)]
pub enum InstallerError {
    #[error(transparent)]
    Update(#[from] UpdateError),
    #[error(
        "no display is available to open a window; run `vibecord-installer install` to install from a terminal"
    )]
    NoDisplay,
    #[error(
        "opening the window failed; run `vibecord-installer install` to install from a terminal"
    )]
    Window(#[source] eframe::Error),
    #[cfg(windows)]
    #[error("reopening the installer without a console window failed")]
    Relaunch(#[source] io::Error),
    #[error(transparent)]
    Worker(#[from] WorkerError),
    #[error("vibecord is not installed")]
    NotInstalled,
    #[error("starting {program} failed")]
    Start {
        program: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("vibecord could not uninstall itself ({status}): {output}")]
    Uninstall { status: ExitStatus, output: String },
    #[error("writing the launch log {path} failed")]
    LaunchLog {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("vibecord stopped right after starting ({status}):\n{output}")]
    LaunchStopped { status: ExitStatus, output: String },
}

#[derive(Debug, thiserror::Error)]
pub enum WorkerError {
    #[error("starting the background runtime failed")]
    Runtime(#[source] io::Error),
    #[error("starting the background thread failed")]
    Thread(#[source] io::Error),
}

pub fn describe_reason(error: &dyn Error) -> String {
    let mut text = error.to_string();
    let mut source = error.source();

    while let Some(cause) = source {
        text.push_str(&format!(": {cause}"));
        source = cause.source();
    }

    text
}

pub fn describe(error: &dyn Error) -> String {
    let mut text = format!("error: {error}");
    let mut source = error.source();

    while let Some(cause) = source {
        text.push_str(&format!("\n  caused by: {cause}"));
        source = cause.source();
    }

    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_cause_gets_its_own_line() {
        let error = InstallerError::Start {
            program: PathBuf::from("vibecord"),
            source: io::Error::other("denied"),
        };

        assert_eq!(
            describe(&error),
            "error: starting vibecord failed\n  caused by: denied"
        );
    }
}
