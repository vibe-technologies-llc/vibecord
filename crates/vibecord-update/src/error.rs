use std::{io, path::PathBuf, process::ExitStatus};

use vibecord_sync::HttpError;

#[derive(Debug, thiserror::Error)]
pub enum UpdateError {
    #[error("the platform reports no cache directory to build in")]
    NoCacheDirectory,
    #[error("the platform reports no local data directory to install to")]
    NoDataDirectory,
    #[error("`{text}` is not a full commit hash")]
    InvalidCommit { text: String },
    #[error("asking GitHub for the newest version failed")]
    Lookup(#[source] HttpError),
    #[error(
        "this network address has used up GitHub's hourly lookups, which everyone behind it shares; try again in {minutes} min"
    )]
    RateLimited { minutes: u64 },
    #[error("GitHub answered {status} when asked for the newest version")]
    LookupRefused { status: u16 },
    #[error("GitHub's answer about the newest version could not be read")]
    LookupUnreadable,
    #[error("no version has passed its checks yet")]
    NothingPublished,
    #[error("no earlier version has been recorded; one is recorded at each update")]
    NoPreviousVersion,
    #[error("the record of earlier versions in {path} could not be read")]
    HistoryUnreadable { path: PathBuf },
    #[error(
        "the record of earlier versions in {path} has format {found}, newer than the {supported} this vibecord reads"
    )]
    HistoryTooNew {
        path: PathBuf,
        found: u32,
        supported: u32,
    },
    #[error("another vibecord build is already running")]
    Busy,
    #[error("downloading {what} failed")]
    Download {
        what: &'static str,
        #[source]
        source: HttpError,
    },
    #[error("unpacking the source into {path} failed")]
    Unpack {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("the downloaded source is not a single vibecord folder")]
    UnexpectedSource,
    #[error("accessing {path} failed")]
    File {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("vibecord cannot download Rust for this platform; install it from https://rustup.rs")]
    UnsupportedPlatform,
    #[error("the downloaded Rust installer does not match its published checksum")]
    ChecksumMismatch,
    #[error("no C linker was found; install your distribution's `gcc` package")]
    LinkerMissing,
    #[error(
        "the Visual Studio C++ build tools were not found; install them from https://visualstudio.microsoft.com/visual-cpp-build-tools/"
    )]
    BuildToolsMissing,
    #[error("starting {program} failed")]
    Start {
        program: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("installing Rust failed ({status})")]
    RustInstall { status: ExitStatus },
    #[error("{program} did not say which version it is")]
    UnknownCargo { program: PathBuf },
    #[error("building vibecord failed ({status}); the full log is in {log}")]
    Build { status: ExitStatus, log: PathBuf },
    #[error("the new version could not install itself: {output}")]
    Install { output: String },
}
