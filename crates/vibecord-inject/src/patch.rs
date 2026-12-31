#[cfg(unix)]
use std::{ptr, slice};

#[cfg(unix)]
use crate::hook::HookError;

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::*;

#[cfg(unix)]
fn page_size() -> usize {
    let reported = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };

    usize::try_from(reported).unwrap_or(0).max(4096)
}

#[cfg(unix)]
pub struct ExecBuffer {
    pointer: *mut u8,
    len: usize,
}

#[cfg(unix)]
const STEP: usize = 2 * 1024 * 1024;
#[cfg(unix)]
const MAX_STEPS: usize = 256;

#[cfg(unix)]
impl ExecBuffer {
    fn map(hint: *mut libc::c_void, len: usize, flags: i32) -> *mut libc::c_void {
        unsafe { libc::mmap(hint, len, libc::PROT_READ | libc::PROT_WRITE, flags, -1, 0) }
    }

    pub fn reserve_near(anchor: usize, capacity: usize) -> Result<Self, HookError> {
        let page = page_size();
        let len = capacity.max(1).next_multiple_of(page);
        let base = anchor & !(page - 1);

        for step in 1..=MAX_STEPS {
            let Some(hint) = base.checked_sub(step * STEP) else {
                break;
            };

            let mapping = Self::map(
                hint as *mut libc::c_void,
                len,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_FIXED_NOREPLACE,
            );

            if mapping == hint as *mut libc::c_void {
                return Ok(Self {
                    pointer: mapping.cast::<u8>(),
                    len,
                });
            }

            if mapping != libc::MAP_FAILED {
                unsafe { libc::munmap(mapping, len) };
            }
        }

        let mapping = Self::map(
            ptr::null_mut(),
            len,
            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
        );

        if mapping == libc::MAP_FAILED {
            return Err(HookError::Allocate { errno: errno() });
        }

        Ok(Self {
            pointer: mapping.cast::<u8>(),
            len,
        })
    }

    pub fn as_ptr(&self) -> *const u8 {
        self.pointer
    }

    pub fn seal(&mut self, code: &[u8]) -> Result<(), HookError> {
        if code.len() > self.len {
            return Err(HookError::Allocate {
                errno: libc::ENOMEM,
            });
        }

        unsafe {
            ptr::copy_nonoverlapping(code.as_ptr(), self.pointer, code.len());

            if libc::mprotect(
                self.pointer.cast(),
                self.len,
                libc::PROT_READ | libc::PROT_EXEC,
            ) != 0
            {
                return Err(HookError::Protect {
                    address: self.pointer as usize,
                    errno: errno(),
                });
            }
        }

        Ok(())
    }
}

#[cfg(unix)]
impl Drop for ExecBuffer {
    fn drop(&mut self) {
        unsafe {
            libc::munmap(self.pointer.cast(), self.len);
        }
    }
}

#[cfg(unix)]
unsafe fn with_writable<T>(
    target: *mut u8,
    len: usize,
    body: impl FnOnce() -> T,
) -> Result<T, HookError> {
    let page = page_size();
    let start = (target as usize) & !(page - 1);

    let span = ((target as usize) + len - start).next_multiple_of(page);
    let page_ptr = start as *mut libc::c_void;

    let protect = |flags| unsafe {
        if libc::mprotect(page_ptr, span, flags) == 0 {
            Ok(())
        } else {
            Err(HookError::Protect {
                address: start,
                errno: errno(),
            })
        }
    };

    protect(libc::PROT_READ | libc::PROT_WRITE | libc::PROT_EXEC)?;

    let outcome = body();

    protect(libc::PROT_READ | libc::PROT_EXEC)?;

    Ok(outcome)
}

#[cfg(unix)]
pub unsafe fn overwrite(target: *mut u8, bytes: &[u8]) -> Result<(), HookError> {
    unsafe {
        with_writable(target, bytes.len(), || {
            ptr::copy_nonoverlapping(bytes.as_ptr(), target, bytes.len());
        })
    }
}

#[cfg(unix)]
pub unsafe fn make_data_writable(target: *mut u8, len: usize) -> Result<(), HookError> {
    let page = page_size();
    let start = (target as usize) & !(page - 1);

    let span = ((target as usize) + len - start).next_multiple_of(page);

    if unsafe {
        libc::mprotect(
            start as *mut libc::c_void,
            span,
            libc::PROT_READ | libc::PROT_WRITE,
        )
    } == 0
    {
        Ok(())
    } else {
        Err(HookError::Protect {
            address: start,
            errno: errno(),
        })
    }
}

#[cfg(unix)]
pub unsafe fn write_data(target: *mut u8, bytes: &[u8]) {
    unsafe { ptr::copy_nonoverlapping(bytes.as_ptr(), target, bytes.len()) };
}

#[cfg(unix)]
pub unsafe fn restore(target: *mut u8, original: &[u8]) -> Result<(), HookError> {
    unsafe { overwrite(target, original) }
}

#[cfg(unix)]
pub unsafe fn read_prologue<'a>(target: *const u8, len: usize) -> &'a [u8] {
    unsafe { slice::from_raw_parts(target, len) }
}

#[cfg(unix)]
fn errno() -> i32 {
    unsafe { *libc::__errno_location() }
}
