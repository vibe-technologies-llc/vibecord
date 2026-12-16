#![allow(clippy::missing_safety_doc)]

mod hook;
mod hooks;
mod image;
mod memo;
mod patch;
mod registry;
mod scan;
mod status;

use std::{path::PathBuf, sync::OnceLock};

use parking_lot::Mutex;
use tracing::{info, warn};

pub use crate::{
    hook::{HookError, InlineHook, Trampoline},
    image::{ImageError, Located, MainImage},
    memo::CACHE_PATH_ENV,
    registry::{Hook, Installed},
    scan::{FindResult, Pattern, PatternError},
    status::{HookReport, HookState, InjectReport, STATUS_PATH_ENV},
};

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

    let hooks = hooks::builtin();

    info!(
        image = %image.path().display(),
        executable_bytes = image.executable_bytes(),
        hooks = hooks.len(),
        "injection engine starting"
    );

    image.prepare();

    let installed = registry::install_all(&image, &hooks);

    if let Err(error) = image.save_memo() {
        warn!(%error, "saving the injection scan cache failed");
    }

    let report = InjectReport {
        image: image.path().display().to_string(),
        executable_bytes: image.executable_bytes(),
        hooks: installed.reports.clone(),
    };

    let _ = ENGINE.set(Mutex::new(installed));

    report
}
