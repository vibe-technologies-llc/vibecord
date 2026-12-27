use std::{fs, path::Path, process::Stdio, time::Duration};

use tokio::{process::Command, time::timeout};
use vibecord_update::{Updater, installed_binary};

use crate::{error::InstallerError, state::Installation};

const LAUNCH_LOG: &str = "launch.log";
const LAUNCH_GRACE: Duration = Duration::from_secs(5);
const LOG_TAIL_LINES: usize = 40;

#[cfg(windows)]
const LAUNCH_ARGUMENTS: &[&str] = &["run", "--temporary-trust"];
#[cfg(not(windows))]
const LAUNCH_ARGUMENTS: &[&str] = &["run"];

pub async fn inspect(updater: &Updater) -> Result<Installation, InstallerError> {
    if !installed_binary()?.is_file() {
        return Ok(Installation::Missing);
    }

    Ok(Installation::Present(updater.installed().await?))
}

pub async fn uninstall(updater: &Updater) -> Result<Option<String>, InstallerError> {
    let binary = installed_binary()?;
    let mut removed = None;

    if binary.is_file() {
        let output = Command::new(&binary)
            .arg("uninstall")
            .stdin(Stdio::null())
            .output()
            .await
            .map_err(|source| InstallerError::Start {
                program: binary.clone(),
                source,
            })?;

        if !output.status.success() {
            return Err(InstallerError::Uninstall {
                status: output.status,
                output: String::from_utf8_lossy(&output.stderr).trim().to_owned(),
            });
        }

        removed = Some(String::from_utf8_lossy(&output.stdout).into_owned());
    }

    updater.clear()?;
    Ok(removed)
}

#[cfg(unix)]
fn detach(command: &mut Command) {
    command.process_group(0);
}

#[cfg(windows)]
fn detach(command: &mut Command) {
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    command.creation_flags(CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW);
}

fn tail(text: &str) -> String {
    let lines: Vec<&str> = text.trim_end().lines().collect();

    lines[lines.len().saturating_sub(LOG_TAIL_LINES)..].join("\n")
}

fn create_log(path: &Path) -> Result<fs::File, InstallerError> {
    let failed = |source| InstallerError::LaunchLog {
        path: path.to_owned(),
        source,
    };

    if let Some(directory) = path.parent() {
        fs::create_dir_all(directory).map_err(failed)?;
    }

    fs::File::create(path).map_err(failed)
}

pub async fn start(updater: &Updater) -> Result<(), InstallerError> {
    let binary = installed_binary()?;

    if !binary.is_file() {
        return Err(InstallerError::NotInstalled);
    }

    let log = updater.build_directory().with_file_name(LAUNCH_LOG);
    let mut command = Command::new(&binary);

    command
        .args(LAUNCH_ARGUMENTS)
        .env("NO_COLOR", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(create_log(&log)?);
    detach(&mut command);

    let failed = |source| InstallerError::Start {
        program: binary.clone(),
        source,
    };
    let mut child = command.spawn().map_err(failed)?;

    match timeout(LAUNCH_GRACE, child.wait()).await {
        Err(_still_running) => Ok(()),

        Ok(status) => {
            let status = status.map_err(failed)?;

            if status.success() {
                return Ok(());
            }

            let output = fs::read(&log).unwrap_or_default();

            Err(InstallerError::LaunchStopped {
                status,
                output: tail(&String::from_utf8_lossy(&output)),
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_end_of_a_long_log_is_shown() {
        let log: String = (0..100).map(|line| format!("line {line}\n")).collect();

        let shown = tail(&log);

        assert_eq!(shown.lines().count(), LOG_TAIL_LINES);
        assert!(shown.starts_with("line 60\n"));
        assert!(shown.ends_with("line 99"));
        assert_eq!(tail("short\n"), "short");
    }
}
