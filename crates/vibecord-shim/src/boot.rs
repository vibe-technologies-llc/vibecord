use std::{fs, path::PathBuf};

use vibecord_surface::SHIM_INJECT_CLIENT_ENV;

fn is_target_client() -> bool {
    let Some(client) = std::env::var_os(SHIM_INJECT_CLIENT_ENV).map(PathBuf::from) else {
        return false;
    };

    let Ok(executable) = fs::read_link("/proc/self/exe") else {
        return false;
    };

    fs::canonicalize(&client).unwrap_or(client)
        == fs::canonicalize(&executable).unwrap_or(executable)
}

extern "C" fn start() {
    if is_target_client() {
        vibecord_inject::init();
    }
}

#[used]
static FINGERPRINT_TAG: &str = vibecord_inject::FINGERPRINT_TAG;

#[used]
#[unsafe(link_section = ".init_array")]
static INIT: extern "C" fn() = start;
