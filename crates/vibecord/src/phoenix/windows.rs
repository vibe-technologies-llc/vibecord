use std::{
    ffi::OsString,
    io,
    mem::offset_of,
    os::windows::{
        ffi::OsStringExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::{Path, PathBuf},
    time::Duration,
};

use vibecord_surface::path_in_install;
use windows_sys::{
    Wdk::System::Threading::{NtQueryInformationProcess, ProcessCommandLineInformation},
    Win32::{
        Foundation::{HANDLE, STILL_ACTIVE, UNICODE_STRING, WAIT_OBJECT_0},
        System::{
            ProcessStatus::K32EnumProcesses,
            Threading::{
                GetExitCodeProcess, OpenProcess, PROCESS_QUERY_INFORMATION,
                PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE,
                QueryFullProcessImageNameW, TerminateProcess, WaitForSingleObject,
            },
        },
    },
};

const LONGEST_PATH: usize = 32768;
const TERMINATED: u32 = 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Access {
    Look,
    Inspect,
    Stop,
}

impl Access {
    fn rights(self) -> u32 {
        match self {
            Self::Look => PROCESS_QUERY_LIMITED_INFORMATION,

            Self::Inspect => PROCESS_QUERY_INFORMATION,

            Self::Stop => PROCESS_QUERY_INFORMATION | PROCESS_TERMINATE | PROCESS_SYNCHRONIZE,
        }
    }
}

#[derive(Debug)]
pub struct ProcessHandle {
    pid: u32,
    handle: OwnedHandle,
}

impl ProcessHandle {
    pub fn open(pid: u32, access: Access) -> Option<Self> {
        let process = unsafe { OpenProcess(access.rights(), 0, pid) };

        if process.is_null() {
            return None;
        }

        Some(Self {
            pid,
            handle: unsafe { OwnedHandle::from_raw_handle(process) },
        })
    }

    pub fn pid(&self) -> u32 {
        self.pid
    }

    pub fn raw(&self) -> HANDLE {
        self.handle.as_raw_handle()
    }

    pub fn executable(&self) -> Option<PathBuf> {
        let mut buffer = vec![0u16; LONGEST_PATH];

        let mut length = buffer.len() as u32;

        let read =
            unsafe { QueryFullProcessImageNameW(self.raw(), 0, buffer.as_mut_ptr(), &mut length) };

        (read != 0).then(|| OsString::from_wide(&buffer[..length as usize]).into())
    }

    pub fn command_line(&self) -> Option<String> {
        let mut buffer =
            vec![0u64; (size_of::<UNICODE_STRING>() + usize::from(u16::MAX)).div_ceil(8) + 1];

        let size = size_of_val(buffer.as_slice());

        let status = unsafe {
            NtQueryInformationProcess(
                self.raw(),
                ProcessCommandLineInformation,
                buffer.as_mut_ptr().cast(),
                size as u32,
                std::ptr::null_mut(),
            )
        };

        if status < 0 {
            return None;
        }

        let bytes = unsafe { std::slice::from_raw_parts(buffer.as_ptr().cast::<u8>(), size) };
        let length =
            u16::from_ne_bytes(*bytes[offset_of!(UNICODE_STRING, Length)..].first_chunk()?);
        let text =
            usize::from_ne_bytes(*bytes[offset_of!(UNICODE_STRING, Buffer)..].first_chunk()?);

        let start = text.checked_sub(bytes.as_ptr() as usize)?;
        let end = start.checked_add(usize::from(length))?;

        let units: Vec<u16> = bytes
            .get(start..end)?
            .as_chunks()
            .0
            .iter()
            .map(|unit| u16::from_ne_bytes(*unit))
            .collect();

        Some(String::from_utf16_lossy(&units))
    }

    pub fn terminate(&self) -> io::Result<()> {
        if unsafe { TerminateProcess(self.raw(), TERMINATED) } == 0 {
            return Err(io::Error::last_os_error());
        }

        Ok(())
    }

    pub fn exits_within(&self, limit: Duration) -> bool {
        let milliseconds = u32::try_from(limit.as_millis()).unwrap_or(u32::MAX - 1);

        unsafe { WaitForSingleObject(self.raw(), milliseconds) == WAIT_OBJECT_0 }
    }

    pub fn is_alive(&self) -> bool {
        let mut code = 0;

        unsafe { GetExitCodeProcess(self.raw(), &mut code) != 0 && code == STILL_ACTIVE as u32 }
    }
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

    let root = std::path::absolute(root)?.to_string_lossy().to_lowercase();
    let root = Path::new(root.trim_start_matches(r"\\?\"));

    pids.retain(|pid| {
        let Some(path) =
            ProcessHandle::open(*pid, Access::Look).and_then(|process| process.executable())
        else {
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

#[cfg(test)]
mod tests {
    use super::*;

    fn this_process() -> ProcessHandle {
        ProcessHandle::open(std::process::id(), Access::Inspect).unwrap()
    }

    #[test]
    fn a_process_tells_its_executable_and_is_stopped_only_with_the_right_to() {
        let this = this_process();

        assert_eq!(
            this.executable().unwrap().canonicalize().unwrap(),
            std::env::current_exe().unwrap().canonicalize().unwrap()
        );
        assert!(this.terminate().is_err());
    }

    #[test]
    fn a_process_tells_its_command_line() {
        let command_line = this_process().command_line().unwrap();

        for argument in std::env::args() {
            assert!(command_line.contains(&argument));
        }
    }
}
