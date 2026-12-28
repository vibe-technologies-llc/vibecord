use std::{
    io::Write,
    path::{Path, PathBuf},
    process::Stdio,
    thread,
};

use http::Method;
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    process::Command,
    task::spawn_blocking,
};
use vibecord_sync::{HttpsClient, Outgoing};

use crate::{
    Commit, REPOSITORY, Release, UpdateError, installed_binary, release, source,
    toolchain::{self, Toolchain},
    workspace::{Workspace, binary_name, file_error, remove_directory},
};

const SOURCE_LIMIT: u64 = 128 * 1024 * 1024;
const NATIVE_CPU: &str = "-Ctarget-cpu=native";
const COMMIT_ENV: &str = "VIBECORD_COMMIT";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pace {
    Full,
    Background,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Progress {
    Downloading { received: u64, total: Option<u64> },
    InstallingRust,
    Building { crates: u32, current: String },
    Installing,
}

pub type Report<'a> = &'a (dyn Fn(Progress) + Send + Sync);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Built {
    pub commit: Commit,
    pub binary: PathBuf,
}

#[derive(Debug)]
#[must_use]
pub struct Installed {
    pub unrecorded: Option<UpdateError>,
}

#[derive(Clone)]
pub struct Updater {
    https: HttpsClient,
    workspace: Workspace,
}

impl Updater {
    pub fn new() -> Result<Self, UpdateError> {
        Ok(Self {
            https: HttpsClient::new().map_err(UpdateError::Lookup)?,
            workspace: Workspace::discover()?,
        })
    }

    pub fn build_directory(&self) -> &Path {
        self.workspace.root()
    }

    pub async fn installed(&self) -> Result<Option<Commit>, UpdateError> {
        let output = Command::new(installed_binary()?)
            .arg("--version")
            .stdin(Stdio::null())
            .output()
            .await;

        Ok(output
            .ok()
            .and_then(|output| Commit::in_version(&String::from_utf8_lossy(&output.stdout))))
    }

    pub async fn latest(&self) -> Result<Release, UpdateError> {
        release::latest(&self.https).await
    }

    pub fn ready(&self) -> Option<Built> {
        self.workspace.ready()
    }

    pub async fn build(
        &self,
        commit: &Commit,
        pace: Pace,
        report: Report<'_>,
    ) -> Result<Built, UpdateError> {
        let _lock = self.workspace.lock()?;

        if let Some(built) = self.ready().filter(|built| built.commit == *commit) {
            return Ok(built);
        }

        self.workspace.forget_ready()?;
        self.fetch_source(commit, report).await?;

        let toolchain = toolchain::choose(&self.https, &self.workspace, report).await?;
        let binary = self.compile(&toolchain, commit, pace, report).await?;

        let built = Built {
            commit: commit.clone(),
            binary,
        };

        self.workspace.mark_ready(&built)?;
        Ok(built)
    }

    pub fn previous(&self, installed: Option<&Commit>) -> Result<Commit, UpdateError> {
        self.workspace.history().previous(installed)
    }

    pub fn skipped(&self) -> Result<Option<Commit>, UpdateError> {
        self.workspace.history().skipped()
    }

    pub fn unskip(&self) -> Result<(), UpdateError> {
        self.workspace.history().unskip()
    }

    pub fn remember_replaced(
        &self,
        replaced: Option<&Commit>,
        installed: &Commit,
    ) -> Result<(), UpdateError> {
        self.workspace.history().replaced(replaced, installed)
    }

    pub async fn build_back(
        &self,
        commit: &Commit,
        left: Option<&Commit>,
        pace: Pace,
        report: Report<'_>,
    ) -> Result<Built, UpdateError> {
        let built = self.build(commit, pace, report).await?;

        if let Some(left) = left {
            self.workspace.history().skip(left)?;
        }

        Ok(built)
    }

    pub async fn install(
        &self,
        built: &Built,
        report: Report<'_>,
    ) -> Result<Installed, UpdateError> {
        report(Progress::Installing);

        let replaced = self.installed().await.ok().flatten();

        let output = Command::new(&built.binary)
            .arg("install")
            .stdin(Stdio::null())
            .output()
            .await
            .map_err(|source| UpdateError::Start {
                program: built.binary.clone(),
                source,
            })?;

        if !output.status.success() {
            return Err(UpdateError::Install {
                output: String::from_utf8_lossy(&output.stderr).trim().to_owned(),
            });
        }

        self.forget_ready()?;

        Ok(Installed {
            unrecorded: self
                .remember_replaced(replaced.as_ref(), &built.commit)
                .err(),
        })
    }

    pub fn forget_ready(&self) -> Result<(), UpdateError> {
        self.workspace.forget_ready()
    }

    pub fn clear(&self) -> Result<(), UpdateError> {
        drop(self.workspace.lock()?);
        remove_directory(self.workspace.root())
    }

    async fn fetch_source(&self, commit: &Commit, report: Report<'_>) -> Result<(), UpdateError> {
        let archive = self.workspace.archive();
        let url = format!("https://codeload.github.com/{REPOSITORY}/tar.gz/{commit}");

        self.https
            .download(
                Outgoing::new(Method::GET, url),
                &archive,
                SOURCE_LIMIT,
                &|received, total| report(Progress::Downloading { received, total }),
            )
            .await
            .map_err(|source| UpdateError::Download {
                what: "vibecord's source",
                source,
            })?;

        let (unpacking, source) = (self.workspace.unpacking(), self.workspace.source());

        spawn_blocking(move || source::unpack(&archive, &unpacking, &source))
            .await
            .map_err(|_| UpdateError::UnexpectedSource)?
    }

    async fn compile(
        &self,
        toolchain: &Toolchain,
        commit: &Commit,
        pace: Pace,
        report: Report<'_>,
    ) -> Result<PathBuf, UpdateError> {
        let target = self.workspace.target();
        let log = self.workspace.log();
        let mut written = std::fs::File::create(&log).map_err(file_error(&log))?;

        let mut child = paced(toolchain.cargo(), pace)
            .args(["build", "--release", "--locked", "--target"])
            .arg(&toolchain.host)
            .args(["-p", "vibecord"])
            .args(shim_package())
            .current_dir(self.workspace.source())
            .envs(
                toolchain
                    .environment()
                    .iter()
                    .map(|(name, value)| (name, value)),
            )
            .env("CARGO_TARGET_DIR", &target)
            .env("CARGO_ENCODED_RUSTFLAGS", NATIVE_CPU)
            .env("CARGO_TERM_COLOR", "never")
            .env("CARGO_TERM_PROGRESS_WHEN", "never")
            .env(COMMIT_ENV, commit.as_str())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|source| UpdateError::Start {
                program: toolchain.cargo().to_owned(),
                source,
            })?;

        if let Some(output) = child.stderr.take() {
            let mut lines = BufReader::new(output).lines();
            let mut crates = 0;

            while let Ok(Some(line)) = lines.next_line().await {
                let _ = writeln!(written, "{line}");

                if let Some(current) = compiling(&line) {
                    crates += 1;
                    report(Progress::Building {
                        crates,
                        current: current.to_owned(),
                    });
                }
            }
        }

        let status = child.wait().await.map_err(|source| UpdateError::Start {
            program: toolchain.cargo().to_owned(),
            source,
        })?;

        if !status.success() {
            return Err(UpdateError::Build { status, log });
        }

        Ok(target
            .join(&toolchain.host)
            .join("release")
            .join(binary_name()))
    }
}

fn compiling(line: &str) -> Option<&str> {
    line.trim_start()
        .strip_prefix("Compiling ")?
        .split(' ')
        .next()
}

fn shim_package() -> &'static [&'static str] {
    if cfg!(target_os = "linux") {
        &["-p", "vibecord-shim"]
    } else {
        &[]
    }
}

fn background_jobs() -> String {
    let threads = thread::available_parallelism().map_or(1, usize::from);

    (threads / 2).max(1).to_string()
}

#[cfg(unix)]
fn paced(cargo: &Path, pace: Pace) -> Command {
    match pace {
        Pace::Full => Command::new(cargo),

        Pace::Background => {
            let mut command = Command::new("nice");

            command
                .args(["-n", "19"])
                .arg(cargo)
                .env("CARGO_BUILD_JOBS", background_jobs());
            command
        }
    }
}

#[cfg(windows)]
fn paced(cargo: &Path, pace: Pace) -> Command {
    const IDLE_PRIORITY_CLASS: u32 = 0x40;

    let mut command = Command::new(cargo);

    if pace == Pace::Background {
        command
            .creation_flags(IDLE_PRIORITY_CLASS)
            .env("CARGO_BUILD_JOBS", background_jobs());
    }

    command
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cargo_lines_name_the_crate_being_built() {
        assert_eq!(compiling("   Compiling serde v1.0.230"), Some("serde"));
        assert_eq!(compiling("    Finished `release` profile"), None);
    }
}
