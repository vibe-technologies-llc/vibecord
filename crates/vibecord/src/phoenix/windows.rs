use std::{
    ffi::OsString,
    io,
    os::windows::ffi::OsStringExt,
    path::{Path, PathBuf},
};

use vibecord_surface::path_in_install;
use windows_sys::Win32::{
    Foundation::CloseHandle,
    System::{
        ProcessStatus::K32EnumProcesses,
        Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW},
    },
};

fn executable(pid: u32, buffer: &mut [u16]) -> Option<PathBuf> {
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };

    if process.is_null() {
        return None;
    }

    let mut length = buffer.len() as u32;

    let read = unsafe {
        let read = QueryFullProcessImageNameW(process, 0, buffer.as_mut_ptr(), &mut length);

        CloseHandle(process);
        read
    };

    (read != 0).then(|| OsString::from_wide(&buffer[..length as usize]).into())
}

pub fn running_processes(root: &Path) -> io::Result<Vec<u32>> {
    let mut pids = vec![0; 512];

    loop {
        let capacity = size_of_val(pids.as_slice()) as u32;
        let mut bytes = 0;

        if unsafe { K32EnumProcesses(pids.as_mut_ptr(), capacity, &mut bytes) } == 0 {
            return Err(io::Error::last_os_error());
        }

        if bytes < capacity {
            pids.truncate(bytes as usize / size_of::<u32>());
            break;
        }

        pids.resize(pids.len() * 2, 0);
    }

    let mut buffer = vec![0; 32768];
    let root = std::path::absolute(root)?.to_string_lossy().to_lowercase();
    let root = Path::new(root.trim_start_matches(r"\\?\"));

    pids.retain(|pid| {
        let Some(path) = executable(*pid, &mut buffer) else {
            return false;
        };

        if !path
            .file_name()
            .is_some_and(|name| name.eq_ignore_ascii_case("Discord.exe"))
        {
            return false;
        }

        let path = path.to_string_lossy().to_lowercase();

        path_in_install(root, Path::new(&path)).is_some()
    });

    Ok(pids)
}
