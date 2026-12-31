use std::{ffi::c_void, path::PathBuf};

use vibecord_surface::SHIM_INJECT_CLIENT_ENV;
use windows_sys::Win32::{
    Foundation::{HINSTANCE, TRUE},
    System::LibraryLoader::DisableThreadLibraryCalls,
};

const PROCESS_ATTACH: u32 = 1;

fn resolved(path: PathBuf) -> PathBuf {
    std::fs::canonicalize(&path).unwrap_or(path)
}

fn same_path(left: PathBuf, right: PathBuf) -> bool {
    let left = resolved(left);
    let right = resolved(right);

    left.to_string_lossy()
        .eq_ignore_ascii_case(&right.to_string_lossy())
}

fn is_target_client() -> bool {
    let Some(client) = std::env::var_os(SHIM_INJECT_CLIENT_ENV).map(PathBuf::from) else {
        return false;
    };
    let Ok(executable) = std::env::current_exe() else {
        return false;
    };

    same_path(client, executable)
}

/// Called by the launcher only after the DLL has been mapped into Phoenix.
///
/// `DllMain` must stay minimal: queueing an APC there is unreliable because a
/// loader thread is not required to enter an alertable wait. The launcher calls
/// this export on a dedicated remote thread after `LoadLibraryW` completes.
#[unsafe(no_mangle)]
pub extern "system" fn vibecord_shim_start(_: *mut c_void) -> u32 {
    if !is_target_client() {
        return 0;
    }

    u32::from(std::panic::catch_unwind(vibecord_inject::init).is_ok())
}

#[unsafe(no_mangle)]
unsafe extern "system" fn DllMain(
    library: HINSTANCE,
    event: u32,
    _: *mut c_void,
) -> windows_sys::core::BOOL {
    if event == PROCESS_ATTACH {
        unsafe {
            DisableThreadLibraryCalls(library);
        }
    }

    TRUE
}
