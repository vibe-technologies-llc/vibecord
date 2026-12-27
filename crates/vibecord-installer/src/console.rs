use std::{env, os::windows::process::CommandExt, process::Command};

use windows_sys::Win32::System::Console::GetConsoleProcessList;

use crate::error::InstallerError;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

fn owns_its_console() -> bool {
    let mut processes = [0_u32; 2];

    let attached = unsafe { GetConsoleProcessList(processes.as_mut_ptr(), 2) };

    attached == 1
}

pub fn relaunched_without_console() -> Result<bool, InstallerError> {
    if !owns_its_console() {
        return Ok(false);
    }

    let program = env::current_exe().map_err(InstallerError::Relaunch)?;

    Command::new(program)
        .args(["gui", "--windowless"])
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map_err(InstallerError::Relaunch)?;

    Ok(true)
}
