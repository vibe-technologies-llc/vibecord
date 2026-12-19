use std::{
    ffi::OsString,
    fs,
    os::unix::ffi::OsStringExt,
    path::{Path, PathBuf},
};

use vibecord_surface::{
    SHIM_INJECT_CLIENT_ENV, SHIM_TARGET_ROOT_ENV, is_same_client, starts_a_helper,
};

use crate::interpose::proxy_is_gone;

fn resolved(path: PathBuf) -> PathBuf {
    fs::canonicalize(&path).unwrap_or(path)
}

fn path_from(variable: &str) -> Option<PathBuf> {
    std::env::var_os(variable).map(PathBuf::from).map(resolved)
}

fn is_target_client() -> bool {
    let Some(client) = path_from(SHIM_INJECT_CLIENT_ENV) else {
        return false;
    };
    let Ok(executable) = fs::read_link("/proc/self/exe").map(resolved) else {
        return false;
    };

    let root = path_from(SHIM_TARGET_ROOT_ENV);
    let is_client = is_same_client(
        root.as_deref().unwrap_or(Path::new("")),
        &client,
        &executable,
    );

    is_client && !first_argument().is_some_and(|argument| starts_a_helper(&argument))
}

fn first_argument() -> Option<OsString> {
    let command_line = fs::read("/proc/self/cmdline").ok()?;

    command_line
        .split(|&byte| byte == 0)
        .nth(1)
        .map(|argument| OsString::from_vec(argument.to_vec()))
}

extern "C" fn start() {
    if is_target_client() && !proxy_is_gone() {
        vibecord_inject::init();
    }
}

#[used]
static FINGERPRINT_TAG: &str = vibecord_inject::FINGERPRINT_TAG;

#[used]
#[unsafe(link_section = ".init_array")]
static INIT: extern "C" fn() = start;
