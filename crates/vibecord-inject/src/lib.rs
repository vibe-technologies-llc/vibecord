#![allow(clippy::missing_safety_doc)]

mod abi;
mod functions;
mod hook;
mod hooks;
mod image;
mod memo;
mod parts;
mod patch;
mod registry;
mod scan;
mod shape;
mod status;
#[cfg(unix)]
mod stored;

use std::{path::PathBuf, sync::OnceLock};

#[cfg(unix)]
use std::path::Path;

use parking_lot::Mutex;
use tracing::{info, warn};

pub use crate::{
    hook::{HookError, InlineHook, Trampoline},
    image::{ImageError, Located, MainImage},
    memo::CACHE_PATH_ENV,
    registry::Installed,
    scan::{FindResult, Pattern, PatternError},
    status::{HookReport, HookState, InjectReport, STATUS_PATH_ENV},
};

#[cfg(unix)]
pub use crate::stored::StoredImageError;

pub const FINGERPRINT_TAG: &str = concat!(
    "vibecord-inject-fingerprint:",
    env!("VIBECORD_INJECT_FINGERPRINT"),
    ";"
);

static ENGINE: OnceLock<Mutex<Installed>> = OnceLock::new();

pub fn init() {
    if ENGINE.get().is_some() {
        return;
    }

    let Some(status_path) = std::env::var_os(STATUS_PATH_ENV).map(PathBuf::from) else {
        return;
    };

    let cache = std::env::var_os(CACHE_PATH_ENV).map(PathBuf::from);

    let report = run(cache);

    if let Err(error) = report.write(&status_path) {
        warn!(%error, path = %status_path.display(), "writing the injection status file failed");
    }
}

fn run(cache: Option<PathBuf>) -> InjectReport {
    let image = match MainImage::current() {
        Ok(image) => match cache {
            Some(cache) => image.remembering(cache),
            None => image,
        },

        Err(error) => {
            warn!(%error, "injection engine could not inspect the running image");
            return InjectReport::engine_failure(format!("{error}"));
        }
    };

    let installed = install_into(&image);
    let report = report_on(&image, &installed);

    if let Err(error) = image.save_memo() {
        warn!(%error, "saving the injection scan cache failed");
    }

    let _ = ENGINE.set(Mutex::new(installed));

    report
}

#[cfg(unix)]
pub fn check(client: &Path) -> Result<InjectReport, StoredImageError> {
    let image = stored::load(client)?;
    let installed = install_into(&image);

    Ok(report_on(&image, &installed))
}

fn install_into(image: &MainImage) -> Installed {
    let hooks = hooks::builtin();

    info!(
        image = %image.path().display(),
        executable_bytes = image.executable_bytes(),
        hooks = hooks.len(),
        "injection engine starting"
    );

    image.prepare();

    let kits = hooks::kits::Kits::resolve(image);

    kits.publish();

    registry::install_all(image, &kits, &hooks)
}

fn report_on(image: &MainImage, installed: &Installed) -> InjectReport {
    InjectReport {
        image: image.path().display().to_string(),
        executable_bytes: image.executable_bytes(),
        hooks: installed.reports.clone(),
    }
}
