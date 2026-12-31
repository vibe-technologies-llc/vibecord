use std::{
    ffi::{OsStr, c_void},
    fs, io, mem,
    os::windows::{
        ffi::{OsStrExt, OsStringExt},
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::{Path, PathBuf},
    ptr, thread,
    time::Duration,
};

use tokio::process::Child;
use windows_sys::Win32::{
    Foundation::{
        ERROR_BAD_LENGTH, FreeLibrary, HANDLE, INVALID_HANDLE_VALUE, WAIT_FAILED, WAIT_OBJECT_0,
        WAIT_TIMEOUT,
    },
    System::{
        Diagnostics::{
            Debug::WriteProcessMemory,
            ToolHelp::{
                CreateToolhelp32Snapshot, MODULEENTRY32W, Module32FirstW, Module32NextW,
                TH32CS_SNAPMODULE, TH32CS_SNAPMODULE32, TH32CS_SNAPTHREAD, THREADENTRY32,
                Thread32First, Thread32Next,
            },
        },
        LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW},
        Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE, VirtualAllocEx},
        Threading::{
            CreateRemoteThread, GetExitCodeThread, OpenThread, ResumeThread, THREAD_SUSPEND_RESUME,
            WaitForSingleObject,
        },
    },
};

const REMOTE_LOAD_TIMEOUT: u32 = 15_000;
const REMOTE_INIT_TIMEOUT: u32 = 60_000;
const MODULE_SNAPSHOT_TRIES: usize = 8;
const SNAPSHOT_RETRY_DELAY: Duration = Duration::from_millis(10);
type RemoteEntry = unsafe extern "system" fn(*mut c_void) -> u32;

fn wide(text: &OsStr) -> Vec<u16> {
    text.encode_wide().chain([0]).collect()
}

fn failed(message: &'static str) -> io::Error {
    let source = io::Error::last_os_error();

    io::Error::new(source.kind(), format!("{message}: {source}"))
}

fn primary_thread(pid: u32) -> io::Result<OwnedHandle> {
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) };

    if snapshot == INVALID_HANDLE_VALUE {
        return Err(failed("listing Phoenix threads failed"));
    }

    let snapshot = unsafe { OwnedHandle::from_raw_handle(snapshot) };
    let mut entry = THREADENTRY32 {
        dwSize: size_of::<THREADENTRY32>() as u32,
        ..THREADENTRY32::default()
    };

    let mut found = unsafe { Thread32First(snapshot.as_raw_handle(), &mut entry) } != 0;

    while found {
        if entry.th32OwnerProcessID == pid {
            let thread = unsafe { OpenThread(THREAD_SUSPEND_RESUME, 0, entry.th32ThreadID) };

            if !thread.is_null() {
                return Ok(unsafe { OwnedHandle::from_raw_handle(thread) });
            }
        }

        found = unsafe { Thread32Next(snapshot.as_raw_handle(), &mut entry) } != 0;
    }

    Err(io::Error::new(
        io::ErrorKind::NotFound,
        "Phoenix has no suspended primary thread",
    ))
}

fn same_path(left: &Path, right: &Path) -> bool {
    let left = fs::canonicalize(left).unwrap_or_else(|_| left.to_owned());
    let right = fs::canonicalize(right).unwrap_or_else(|_| right.to_owned());

    left.to_string_lossy()
        .eq_ignore_ascii_case(&right.to_string_lossy())
}

fn module_snapshot(pid: u32) -> io::Result<OwnedHandle> {
    for attempt in 0..MODULE_SNAPSHOT_TRIES {
        let snapshot =
            unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPMODULE | TH32CS_SNAPMODULE32, pid) };

        if snapshot != INVALID_HANDLE_VALUE {
            return Ok(unsafe { OwnedHandle::from_raw_handle(snapshot) });
        }

        let error = io::Error::last_os_error();

        if error.raw_os_error() != Some(ERROR_BAD_LENGTH as i32)
            || attempt + 1 == MODULE_SNAPSHOT_TRIES
        {
            return Err(io::Error::new(
                error.kind(),
                format!("listing Phoenix modules failed: {error}"),
            ));
        }

        thread::sleep(SNAPSHOT_RETRY_DELAY);
    }

    unreachable!("the module snapshot loop always returns")
}

fn remote_module(pid: u32, library: &Path) -> io::Result<usize> {
    for _ in 0..MODULE_SNAPSHOT_TRIES {
        let snapshot = module_snapshot(pid)?;
        let mut entry = MODULEENTRY32W {
            dwSize: size_of::<MODULEENTRY32W>() as u32,
            ..MODULEENTRY32W::default()
        };

        let mut found = unsafe { Module32FirstW(snapshot.as_raw_handle(), &mut entry) } != 0;

        while found {
            let len = entry
                .szExePath
                .iter()
                .position(|unit| *unit == 0)
                .unwrap_or(entry.szExePath.len());
            let path = PathBuf::from(std::ffi::OsString::from_wide(&entry.szExePath[..len]));

            if same_path(&path, library) {
                return Ok(entry.modBaseAddr as usize);
            }

            found = unsafe { Module32NextW(snapshot.as_raw_handle(), &mut entry) } != 0;
        }

        thread::sleep(SNAPSHOT_RETRY_DELAY);
    }

    Err(io::Error::new(
        io::ErrorKind::NotFound,
        "Phoenix did not map the injection DLL",
    ))
}

fn shim_entry_rva(library: &Path) -> io::Result<usize> {
    let local = unsafe { LoadLibraryW(wide(library.as_os_str()).as_ptr()) };

    if local.is_null() {
        return Err(failed("loading the injection DLL locally failed"));
    }

    let entry = unsafe { GetProcAddress(local, c"vibecord_shim_start".as_ptr().cast()) };
    let entry = match entry {
        Some(entry) => entry as usize,

        None => {
            unsafe { FreeLibrary(local) };
            return Err(failed("locating the injection DLL entrypoint failed"));
        }
    };
    let Some(rva) = entry.checked_sub(local as usize) else {
        unsafe { FreeLibrary(local) };
        return Err(io::Error::other(
            "the injection DLL entrypoint is outside its image",
        ));
    };

    if unsafe { FreeLibrary(local) } == 0 {
        return Err(failed("unloading the local injection DLL failed"));
    }

    Ok(rva)
}

fn remote_thread(
    process: HANDLE,
    entry: RemoteEntry,
    parameter: *mut c_void,
    message: &'static str,
) -> io::Result<OwnedHandle> {
    let thread = unsafe {
        CreateRemoteThread(
            process,
            ptr::null(),
            0,
            Some(entry),
            parameter,
            0,
            ptr::null_mut(),
        )
    };

    if thread.is_null() {
        return Err(failed(message));
    }

    Ok(unsafe { OwnedHandle::from_raw_handle(thread) })
}

fn waited(thread: &OwnedHandle, timeout: u32, action: &'static str) -> io::Result<u32> {
    match unsafe { WaitForSingleObject(thread.as_raw_handle(), timeout) } {
        WAIT_OBJECT_0 => {}

        WAIT_TIMEOUT => {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                format!("{action} did not finish in time"),
            ));
        }

        WAIT_FAILED => return Err(failed("waiting for a remote injection thread failed")),

        _ => {
            return Err(io::Error::other(
                "a remote injection thread ended unexpectedly",
            ));
        }
    }

    let mut result = 0;

    if unsafe { GetExitCodeThread(thread.as_raw_handle(), &mut result) } == 0 {
        return Err(failed("reading a remote injection thread result failed"));
    }

    Ok(result)
}

pub fn load_and_resume(child: &Child, library: &Path) -> io::Result<()> {
    let pid = child
        .id()
        .ok_or_else(|| io::Error::other("Phoenix exited before DLL injection"))?;
    let process = child
        .raw_handle()
        .ok_or_else(|| io::Error::other("Phoenix has no process handle"))?
        as HANDLE;
    let thread = primary_thread(pid)?;
    let entry_rva = shim_entry_rva(library)?;
    let path = wide(library.as_os_str());
    let bytes = path.len() * size_of::<u16>();

    let remote = unsafe {
        VirtualAllocEx(
            process,
            ptr::null(),
            bytes,
            MEM_COMMIT | MEM_RESERVE,
            PAGE_READWRITE,
        )
    };

    if remote.is_null() {
        return Err(failed("allocating the DLL path in Phoenix failed"));
    }

    let mut written = 0;

    let copied =
        unsafe { WriteProcessMemory(process, remote, path.as_ptr().cast(), bytes, &mut written) };

    if copied == 0 || written != bytes {
        return Err(failed("writing the DLL path into Phoenix failed"));
    }

    let kernel = unsafe { GetModuleHandleW(wide(OsStr::new("kernel32.dll")).as_ptr()) };

    if kernel.is_null() {
        return Err(failed("locating kernel32.dll failed"));
    }

    let load = unsafe { GetProcAddress(kernel, c"LoadLibraryW".as_ptr().cast()) };
    let load = load.ok_or_else(|| failed("locating LoadLibraryW failed"))?;
    let load = unsafe {
        mem::transmute::<
            unsafe extern "system" fn() -> isize,
            unsafe extern "system" fn(*mut c_void) -> u32,
        >(load)
    };
    let loader_thread = remote_thread(
        process,
        load,
        remote,
        "starting the remote DLL loader failed",
    )?;
    let _ = waited(&loader_thread, REMOTE_LOAD_TIMEOUT, "the remote DLL loader")?;

    let base = remote_module(pid, library)?;
    let entry = base
        .checked_add(entry_rva)
        .ok_or_else(|| io::Error::other("the remote injection entrypoint overflowed"))?;
    let entry = unsafe { mem::transmute::<usize, RemoteEntry>(entry) };
    let entry_thread = remote_thread(
        process,
        entry,
        ptr::null_mut(),
        "starting the injection DLL entrypoint failed",
    )?;

    if waited(
        &entry_thread,
        REMOTE_INIT_TIMEOUT,
        "the injection DLL entrypoint",
    )? != 1
    {
        return Err(io::Error::other(
            "the injection DLL entrypoint did not start",
        ));
    }

    if unsafe { ResumeThread(thread.as_raw_handle()) } == u32::MAX {
        return Err(failed("resuming Phoenix failed"));
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use std::{env, time::Duration};

    use tokio::{process::Command, time::timeout};
    use vibecord_inject::{CACHE_PATH_ENV, InjectReport, STATUS_PATH_ENV};
    use vibecord_surface::SHIM_INJECT_CLIENT_ENV;
    use windows_sys::Win32::System::Threading::CREATE_SUSPENDED;

    use super::*;

    #[test]
    fn wide_paths_end_in_one_nul() {
        let path = wide(OsStr::new(r"C:\Program Files\vibecord_shim.dll"));

        assert_eq!(path.last(), Some(&0));
        assert!(!path[..path.len() - 1].contains(&0));
    }

    #[tokio::test]
    #[ignore = "requires an installed Phoenix client and an explicit debug shim"]
    async fn live_smoke_starts_the_explicit_shim() {
        let client = PathBuf::from(
            env::var_os("VIBECORD_INJECT_SMOKE_CLIENT")
                .expect("VIBECORD_INJECT_SMOKE_CLIENT must name Phoenix"),
        );
        let shim = PathBuf::from(
            env::var_os("VIBECORD_INJECT_SMOKE_SHIM")
                .expect("VIBECORD_INJECT_SMOKE_SHIM must name vibecord_shim.dll"),
        );
        let temporary =
            env::temp_dir().join(format!("vibecord-inject-smoke-{}", std::process::id()));
        let status = temporary.join("status.json");
        let cache = temporary.join("cache.json");

        fs::create_dir_all(&temporary).unwrap();

        let mut command = Command::new(&client);

        command
            .creation_flags(CREATE_SUSPENDED)
            .env(SHIM_INJECT_CLIENT_ENV, &client)
            .env(STATUS_PATH_ENV, &status)
            .env(CACHE_PATH_ENV, &cache)
            .kill_on_drop(true);

        let mut child = command.spawn().unwrap();

        let report: io::Result<InjectReport> = async {
            load_and_resume(&child, &shim)?;

            timeout(Duration::from_secs(60), async {
                loop {
                    if let Ok(report) = InjectReport::load(&status) {
                        return Ok(report);
                    }

                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            })
            .await
            .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "Phoenix wrote no hook report"))?
        }
        .await;

        let _ = child.kill().await;
        let _ = child.wait().await;
        let _ = fs::remove_dir_all(&temporary);

        let report = report.expect("the injected Phoenix process should write a hook report");

        assert_eq!(
            fs::canonicalize(&report.image).unwrap(),
            fs::canonicalize(&client).unwrap()
        );
        assert!(!report.hooks.is_empty());

        println!("{}", serde_json::to_string_pretty(&report).unwrap());

        assert!(
            super::super::native_settings_ready(&report, &client),
            "the injected Phoenix process should install the native Settings bundle"
        );
    }
}
