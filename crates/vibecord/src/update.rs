use std::{
    env, fs, io,
    path::PathBuf,
    process::{Command, ExitStatus},
    sync::LazyLock,
    time::Duration,
};

use parking_lot::Mutex;
use tokio::sync::Notify;
use tracing::{info, warn};
use vibecord_control::{UpdateStage, UpdateView};
use vibecord_proxy::Updates;
use vibecord_update::{Commit, Pace, Progress, Release, UpdateError, Updater, installed_binary};

use crate::{
    launch::{self, report_chain},
    paths::Paths,
};

const FIRST_CHECK: Duration = Duration::from_secs(60);
const CHECK_EVERY: Duration = Duration::from_secs(6 * 60 * 60);
const COMMIT: Option<&str> = option_env!("VIBECORD_COMMIT");

pub fn version() -> &'static str {
    static VERSION: LazyLock<String> = LazyLock::new(|| match own_commit() {
        Some(commit) => format!("{}+{commit}", env!("CARGO_PKG_VERSION")),
        None => env!("CARGO_PKG_VERSION").to_owned(),
    });

    &VERSION
}

pub fn short_version() -> String {
    match own_commit() {
        Some(commit) => format!("{}+{}", env!("CARGO_PKG_VERSION"), commit.short()),
        None => env!("CARGO_PKG_VERSION").to_owned(),
    }
}

fn own_commit() -> Option<Commit> {
    COMMIT.and_then(|commit| Commit::parse(commit).ok())
}

fn is_installed_copy() -> bool {
    let running = env::current_exe().and_then(fs::canonicalize);
    let installed = installed_binary()
        .ok()
        .and_then(|binary| fs::canonicalize(binary).ok());

    matches!((running, installed), (Ok(running), Some(installed)) if running == installed)
}

fn wait_after(error: &UpdateError) -> Duration {
    match error {
        UpdateError::RateLimited { minutes } => Duration::from_secs(minutes * 60),
        _ => CHECK_EVERY,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Turn {
    Check,
    Build,
}

#[derive(Debug)]
struct State {
    own: Option<Commit>,
    automatic: bool,
    stage: UpdateStage,
    asked: Option<Turn>,
    broken: Option<Commit>,
}

impl State {
    fn new(own: Option<Commit>, automatic: bool) -> Self {
        let stage = if own.is_some() {
            UpdateStage::Unchecked
        } else {
            UpdateStage::BuiltByHand
        };

        Self {
            own,
            automatic,
            stage,
            asked: None,
            broken: None,
        }
    }

    fn updates_itself(&self) -> bool {
        self.automatic && self.own.is_some()
    }

    fn ask(&mut self) -> bool {
        let turn = match self.stage {
            UpdateStage::Available { .. } | UpdateStage::BuiltByHand => Turn::Build,

            UpdateStage::Unchecked | UpdateStage::Current | UpdateStage::Failed { .. } => {
                Turn::Check
            }

            UpdateStage::Checking | UpdateStage::Building { .. } | UpdateStage::Ready { .. } => {
                return false;
            }
        };

        self.asked = Some(turn);
        self.stage = UpdateStage::Checking;
        true
    }

    fn next_turn(&mut self) -> Option<Turn> {
        let settled = matches!(self.stage, UpdateStage::Ready { .. });

        self.asked
            .take()
            .or_else(|| (self.updates_itself() && !settled).then_some(Turn::Check))
    }

    fn found(&mut self, release: &Release, turn: Turn) -> bool {
        if self.own.as_ref() == Some(&release.commit) {
            self.stage = UpdateStage::Current;
            return false;
        }

        let commit = release.commit.short().to_owned();
        let worth_trying = self.broken.as_ref() != Some(&release.commit);
        let builds = turn == Turn::Build || (self.updates_itself() && worth_trying);

        self.stage = if builds {
            UpdateStage::Building { commit }
        } else {
            UpdateStage::Available {
                commit,
                summary: release.summary.clone(),
            }
        };

        builds
    }

    fn built(&mut self, commit: &Commit) {
        self.broken = None;
        self.stage = UpdateStage::Ready {
            commit: commit.short().to_owned(),
        };
    }

    fn failed(&mut self, error: &UpdateError, building: Option<&Commit>) {
        if matches!(error, UpdateError::Build { .. }) {
            self.broken = building.cloned();
        }

        self.stage = UpdateStage::Failed {
            detail: report_chain(error),
        };
    }
}

pub struct ClientUpdates {
    updater: Updater,
    state: Mutex<State>,
    changed: Notify,
}

impl Updates for ClientUpdates {
    fn view(&self) -> Option<UpdateView> {
        let state = self.state.lock();

        Some(UpdateView {
            automatic: state.automatic,
            stage: state.stage.clone(),
        })
    }

    fn set_automatic(&self, enabled: bool) {
        self.state.lock().automatic = enabled;

        if enabled {
            self.changed.notify_one();
        }
    }

    fn start(&self) {
        if self.state.lock().ask() {
            self.changed.notify_one();
        }
    }
}

impl ClientUpdates {
    pub fn for_installed_copy(automatic: bool) -> Option<Self> {
        if !is_installed_copy() {
            return None;
        }

        match Updater::new() {
            Ok(updater) => Some(Self {
                updater,
                state: Mutex::new(State::new(own_commit(), automatic)),
                changed: Notify::new(),
            }),

            Err(error) => {
                warn!(error = %report_chain(&error), "vibecord cannot update itself in this launch");
                None
            }
        }
    }

    pub async fn keep_current(&self) {
        let mut wait = FIRST_CHECK;

        loop {
            tokio::select! {
                () = tokio::time::sleep(wait) => {}
                () = self.changed.notified() => {}
            }

            let turn = self.state.lock().next_turn();

            wait = match turn {
                Some(turn) => self
                    .take(turn)
                    .await
                    .map_or_else(|error| wait_after(&error), |()| CHECK_EVERY),
                None => CHECK_EVERY,
            };
        }
    }

    async fn take(&self, turn: Turn) -> Result<(), UpdateError> {
        self.state.lock().stage = UpdateStage::Checking;

        let release = self
            .updater
            .latest()
            .await
            .inspect_err(|error| self.fail(error, None))?;

        if !self.state.lock().found(&release, turn) {
            return Ok(());
        }

        info!(commit = %release.commit, "building a newer vibecord in the background");

        let built = self
            .updater
            .build(&release.commit, Pace::Background, &|_| {})
            .await
            .inspect_err(|error| self.fail(error, Some(&release.commit)))?;

        info!(commit = %built.commit, "a newer vibecord is ready and is installed once Discord closes");
        self.state.lock().built(&built.commit);
        Ok(())
    }

    fn fail(&self, error: &UpdateError, building: Option<&Commit>) {
        warn!(error = %report_chain(error), "updating vibecord failed; this version stays in use");
        self.state.lock().failed(error, building);
    }

    async fn is_still_installed(&self, own: Option<Commit>) -> bool {
        matches!(self.updater.installed().await, Ok(installed) if installed == own)
    }

    pub async fn install_ready(&self) -> bool {
        let Some(built) = self.updater.ready() else {
            return false;
        };

        let own = own_commit();

        if own.as_ref() == Some(&built.commit) || !self.is_still_installed(own).await {
            return false;
        }

        match self.updater.install(&built, &|_| {}).await {
            Ok(()) => {
                info!(commit = %built.commit, "installed a newer vibecord");
                true
            }

            Err(error) => {
                warn!(error = %report_chain(&error), "installing the newer vibecord failed; this version stays in use");
                false
            }
        }
    }
}

fn new_version() -> io::Result<Command> {
    let binary = installed_binary().map_err(io::Error::other)?;
    let mut command = Command::new(binary);

    command.args(env::args_os().skip(1));
    Ok(command)
}

#[cfg(unix)]
pub fn start_new_version() -> io::Result<ExitStatus> {
    use std::os::unix::process::CommandExt;

    Err(new_version()?.exec())
}

#[cfg(windows)]
pub fn start_new_version() -> io::Result<ExitStatus> {
    new_version()?.status()
}

pub fn forget_ready_build() {
    if let Err(error) = Updater::new().and_then(|updater| updater.forget_ready()) {
        warn!(error = %report_chain(&error), "an earlier build could not be forgotten and may replace this copy");
    }
}

pub fn remove_builds() -> Option<PathBuf> {
    let updater = Updater::new().ok()?;
    let directory = updater.build_directory().to_owned();

    if !directory.is_dir() {
        return None;
    }

    match updater.clear() {
        Ok(()) => Some(directory),

        Err(error) => {
            warn!(error = %report_chain(&error), "the folder updates are built in could not be removed");
            None
        }
    }
}

fn print_progress(progress: Progress) {
    match progress {
        Progress::Downloading { received: 0, .. } => println!("Downloading"),
        Progress::Downloading { .. } => {}
        Progress::InstallingRust => println!("Installing a private copy of Rust"),
        Progress::Building { crates, current } => println!("Building {crates}: {current}"),
        Progress::Installing => println!("Installing"),
    }
}

pub async fn from_command_line(paths: &Paths, check: bool) -> Result<(), UpdateError> {
    let updater = Updater::new()?;
    let installed = updater.installed().await?;
    let release = updater.latest().await?;

    println!(
        "installed     {}",
        installed
            .as_ref()
            .map_or("none, or built by hand", Commit::short)
    );
    println!(
        "newest        {} {}",
        release.commit.short(),
        release.summary
    );

    if installed.as_ref() == Some(&release.commit) {
        println!("\nThis is the newest version.");
        return Ok(());
    }

    if check {
        println!("\nRun `vibecord update` to build and install it.");
        return Ok(());
    }

    let built = updater
        .build(&release.commit, Pace::Full, &print_progress)
        .await?;

    if launch::is_running(paths) {
        println!("\nThe new version is built and is installed once Discord closes.");
        return Ok(());
    }

    updater.install(&built, &print_progress).await?;
    println!("\nThe new version is installed.");
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::process::Command as Process;

    use super::*;

    fn commit(digit: char) -> Commit {
        Commit::parse(&digit.to_string().repeat(40)).unwrap()
    }

    fn release(digit: char) -> Release {
        Release {
            commit: commit(digit),
            summary: "Newer".to_owned(),
        }
    }

    fn build_failure() -> UpdateError {
        let status = Process::new(env::current_exe().unwrap())
            .arg("--no-such-option")
            .output()
            .unwrap()
            .status;

        UpdateError::Build {
            status,
            log: PathBuf::from("build.log"),
        }
    }

    #[test]
    fn an_automatic_copy_checks_and_builds_on_its_own() {
        let mut state = State::new(Some(commit('a')), true);

        assert_eq!(state.next_turn(), Some(Turn::Check));
        assert!(!state.found(&release('a'), Turn::Check));
        assert_eq!(state.stage, UpdateStage::Current);

        assert!(state.found(&release('b'), Turn::Check));
        assert!(state.stage.is_busy());

        state.built(&commit('b'));

        assert_eq!(state.next_turn(), None);
        assert!(!state.ask());
    }

    #[test]
    fn a_manual_copy_does_nothing_until_asked() {
        let mut state = State::new(Some(commit('a')), false);

        assert_eq!(state.next_turn(), None);
        assert!(state.ask());
        assert!(!state.ask());
        assert_eq!(state.next_turn(), Some(Turn::Check));
        assert!(!state.found(&release('b'), Turn::Check));
        assert!(matches!(state.stage, UpdateStage::Available { .. }));

        assert!(state.ask());
        assert_eq!(state.next_turn(), Some(Turn::Build));
        assert!(state.found(&release('b'), Turn::Build));
    }

    #[test]
    fn a_copy_built_by_hand_is_replaced_only_when_asked() {
        let mut state = State::new(None, true);

        assert_eq!(state.stage, UpdateStage::BuiltByHand);
        assert_eq!(state.next_turn(), None);
        assert!(state.ask());
        assert_eq!(state.next_turn(), Some(Turn::Build));
    }

    #[test]
    fn a_used_up_allowance_is_waited_out_rather_than_the_whole_interval() {
        let limited = UpdateError::RateLimited { minutes: 12 };

        assert_eq!(wait_after(&limited), Duration::from_secs(720));
        assert_eq!(wait_after(&UpdateError::NothingPublished), CHECK_EVERY);
    }

    #[test]
    fn a_version_that_does_not_build_is_not_tried_again_on_its_own() {
        let mut state = State::new(Some(commit('a')), true);

        assert!(state.found(&release('b'), Turn::Check));

        state.failed(&build_failure(), Some(&commit('b')));

        assert!(matches!(state.stage, UpdateStage::Failed { .. }));
        assert_eq!(state.next_turn(), Some(Turn::Check));
        assert!(!state.found(&release('b'), Turn::Check));
        assert!(state.found(&release('b'), Turn::Build));
        assert!(state.found(&release('c'), Turn::Check));
    }
}
