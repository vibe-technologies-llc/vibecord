use std::{
    io,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    ptr,
};

use tokio::process::{Child, Command};
use windows_sys::Win32::{
    Foundation::{ERROR_MORE_DATA, INVALID_HANDLE_VALUE},
    System::{
        Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
        },
        JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, IsProcessInJob,
            JOB_OBJECT_LIMIT_BREAKAWAY_OK, JOBOBJECT_BASIC_PROCESS_ID_LIST,
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectBasicProcessIdList,
            JobObjectExtendedLimitInformation, QueryInformationJobObject, SetInformationJobObject,
        },
        Threading::{CREATE_SUSPENDED, OpenThread, ResumeThread, THREAD_SUSPEND_RESUME},
    },
};

use crate::phoenix::ProcessHandle;

const RESUME_FAILED: u32 = u32::MAX;
const EXPECTED_PROCESSES: usize = 64;

fn checked(succeeded: i32) -> io::Result<()> {
    if succeeded == 0 {
        return Err(io::Error::last_os_error());
    }

    Ok(())
}

fn owned(handle: *mut std::ffi::c_void) -> io::Result<OwnedHandle> {
    if handle.is_null() || handle == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }

    Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
}

fn threads_of(pid: u32) -> io::Result<Vec<u32>> {
    let snapshot = owned(unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) })?;
    let mut entry = THREADENTRY32 {
        dwSize: size_of::<THREADENTRY32>() as u32,
        ..Default::default()
    };
    let mut threads = Vec::new();

    let mut more = unsafe { Thread32First(snapshot.as_raw_handle(), &mut entry) };

    while more != 0 {
        if entry.th32OwnerProcessID == pid {
            threads.push(entry.th32ThreadID);
        }

        more = unsafe { Thread32Next(snapshot.as_raw_handle(), &mut entry) };
    }

    Ok(threads)
}

fn resume(pid: u32) -> io::Result<()> {
    let threads = threads_of(pid)?;

    if threads.is_empty() {
        return Err(io::ErrorKind::NotFound.into());
    }

    for thread in threads {
        let thread = owned(unsafe { OpenThread(THREAD_SUSPEND_RESUME, 0, thread) })?;

        if unsafe { ResumeThread(thread.as_raw_handle()) } == RESUME_FAILED {
            return Err(io::Error::last_os_error());
        }
    }

    Ok(())
}

pub(super) struct Job(OwnedHandle);

impl Job {
    pub(super) fn new() -> io::Result<Self> {
        let job = owned(unsafe { CreateJobObjectW(ptr::null(), ptr::null()) })?;
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();

        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_BREAKAWAY_OK;

        checked(unsafe {
            SetInformationJobObject(
                job.as_raw_handle(),
                JobObjectExtendedLimitInformation,
                (&raw const limits).cast(),
                size_of_val(&limits) as u32,
            )
        })?;

        Ok(Self(job))
    }

    pub(super) fn start(&self, command: &mut Command) -> io::Result<Child> {
        let child = self.start_suspended(command)?;

        self.resume(&child)?;

        Ok(child)
    }

    pub(super) fn start_suspended(&self, command: &mut Command) -> io::Result<Child> {
        let mut child = command.creation_flags(CREATE_SUSPENDED).spawn()?;

        if let Err(error) = self.adopt(&child) {
            let _ = child.start_kill();

            return Err(error);
        }

        Ok(child)
    }

    pub(super) fn resume(&self, child: &Child) -> io::Result<()> {
        let Some(pid) = child.id() else {
            return Err(io::ErrorKind::NotFound.into());
        };

        resume(pid)
    }

    fn adopt(&self, child: &Child) -> io::Result<()> {
        let (Some(process), Some(pid)) = (child.raw_handle(), child.id()) else {
            return Err(io::ErrorKind::NotFound.into());
        };

        let _ = pid;
        checked(unsafe { AssignProcessToJobObject(self.0.as_raw_handle(), process) })
    }

    pub(super) fn contains(&self, process: &ProcessHandle) -> io::Result<bool> {
        let mut inside = 0;

        checked(unsafe { IsProcessInJob(process.raw(), self.0.as_raw_handle(), &mut inside) })?;

        Ok(inside != 0)
    }

    pub(super) fn processes(&self) -> io::Result<Vec<u32>> {
        let header = std::mem::offset_of!(JOBOBJECT_BASIC_PROCESS_ID_LIST, ProcessIdList)
            / size_of::<usize>();
        let mut buffer = vec![0usize; header + EXPECTED_PROCESSES];

        loop {
            let read = checked(unsafe {
                QueryInformationJobObject(
                    self.0.as_raw_handle(),
                    JobObjectBasicProcessIdList,
                    buffer.as_mut_ptr().cast(),
                    size_of_val(buffer.as_slice()) as u32,
                    ptr::null_mut(),
                )
            });

            match read {
                Ok(()) => {}

                Err(error) if error.raw_os_error() == Some(ERROR_MORE_DATA as i32) => {
                    buffer.resize(buffer.len() * 2, 0);
                    continue;
                }

                Err(error) => return Err(error),
            }

            let list = unsafe { &*buffer.as_ptr().cast::<JOBOBJECT_BASIC_PROCESS_ID_LIST>() };
            let count = list.NumberOfProcessIdsInList as usize;

            return Ok(buffer[header..]
                .iter()
                .take(count)
                .filter_map(|pid| u32::try_from(*pid).ok())
                .collect());
        }
    }
}
