use std::future::Future;

use parking_lot::Mutex;
use tokio::runtime::Runtime;
use vibecord_update::{Commit, Installed, Pace, Progress, Updater};

use crate::{
    error::{InstallerError, WorkerError, describe},
    installation,
    state::{Installation, size_text, step_text},
};

const UNKNOWN_SIZE_STRIDE: u64 = 4 * 1024 * 1024;
const PERCENT_STRIDE: u64 = 10;

fn block_on<T>(work: impl Future<Output = T>) -> Result<T, InstallerError> {
    Ok(Runtime::new().map_err(WorkerError::Runtime)?.block_on(work))
}

#[derive(Default)]
struct Transcript {
    download: Option<(u64, u64)>,
}

impl Transcript {
    fn line(&mut self, progress: &Progress) -> Option<String> {
        let Progress::Downloading { received, total } = *progress else {
            self.download = None;
            return Some(step_text(progress));
        };

        let (milestone, text) = match total.filter(|total| *total > 0) {
            Some(total) => {
                let percent = received.saturating_mul(100) / total;

                (
                    percent / PERCENT_STRIDE,
                    format!("Downloading: {percent}% of {}", size_text(total)),
                )
            }

            None => (received / UNKNOWN_SIZE_STRIDE, step_text(progress)),
        };

        let repeated = self
            .download
            .is_some_and(|(before, reached)| received >= before && milestone == reached);

        self.download = Some((received, milestone));
        (!repeated).then_some(text)
    }
}

fn describe_installation(installation: &Installation) -> String {
    match installation {
        Installation::Missing => "none".to_owned(),
        Installation::Present(Some(commit)) => commit.short().to_owned(),
        Installation::Present(None) => "unknown version".to_owned(),
    }
}

pub fn check() -> Result<(), InstallerError> {
    let updater = Updater::new()?;

    block_on(async {
        let installed = installation::inspect(&updater).await?;

        println!("installed  {}", describe_installation(&installed));

        let newest = updater.latest().await?;

        println!("newest     {} {}", newest.commit.short(), newest.summary);
        Ok(())
    })?
}

fn print_transcript() -> impl Fn(Progress) + Send + Sync {
    let transcript = Mutex::new(Transcript::default());

    move |progress: Progress| {
        if let Some(line) = transcript.lock().line(&progress) {
            println!("{line}");
        }
    }
}

fn warn_if_unrecorded(installed: Installed) {
    if let Some(error) = installed.unrecorded {
        println!("{}", describe(&InstallerError::from(error)));
    }
}

pub fn back() -> Result<(), InstallerError> {
    let updater = Updater::new()?;

    block_on(async {
        let installed = installation::inspect(&updater).await?;
        let previous = updater.previous(installed.commit())?;

        println!(
            "Going back to vibecord {}. A build takes several minutes.",
            previous.short()
        );

        let report = print_transcript();
        let built = updater
            .build_back(&previous, installed.commit(), Pace::Full, &report)
            .await?;

        warn_if_unrecorded(updater.install(&built, &report).await?);
        println!(
            "Installed vibecord {}. If Discord is open, restart it to use this version.",
            previous.short()
        );
        Ok(())
    })?
}

pub fn install(commit: Option<Commit>) -> Result<(), InstallerError> {
    let updater = Updater::new()?;

    block_on(async {
        let installed = installation::inspect(&updater).await?;
        let commit = match commit {
            Some(commit) => commit,
            None => updater.latest().await?.commit,
        };

        if installed == Installation::Present(Some(commit.clone())) {
            println!("vibecord {} is already installed.", commit.short());
            return Ok(());
        }

        println!(
            "Installing vibecord {}. A first build takes several minutes.",
            commit.short()
        );

        let report = print_transcript();
        let built = updater.build(&commit, Pace::Full, &report).await?;

        warn_if_unrecorded(updater.install(&built, &report).await?);
        println!(
            "Installed vibecord {}. If Discord is open, restart it to use this version.",
            commit.short()
        );
        Ok(())
    })?
}

pub fn uninstall() -> Result<(), InstallerError> {
    let updater = Updater::new()?;

    block_on(async {
        match installation::uninstall(&updater).await? {
            Some(output) => print!("{output}"),
            None => println!("vibecord is not installed; there is nothing to uninstall."),
        }

        println!(
            "Removed the build files in {}.",
            updater.build_directory().display()
        );
        Ok(())
    })?
}

#[cfg(test)]
mod tests {
    use super::*;

    fn download(received: u64, total: Option<u64>) -> Progress {
        Progress::Downloading { received, total }
    }

    #[test]
    fn a_download_prints_once_per_step_and_a_new_one_starts_over() {
        let mut transcript = Transcript::default();

        let mut printed = |progress| transcript.line(&progress).is_some();

        assert!(printed(download(1, Some(1000))));
        assert!(!printed(download(99, Some(1000))));
        assert!(printed(download(100, Some(1000))));
        assert!(printed(download(1000, Some(1000))));
        assert!(printed(download(5, Some(1000))));

        assert!(printed(Progress::InstallingRust));
        assert!(printed(download(1, None)));
        assert!(!printed(download(2, None)));
        assert!(printed(download(UNKNOWN_SIZE_STRIDE, None)));
    }
}
