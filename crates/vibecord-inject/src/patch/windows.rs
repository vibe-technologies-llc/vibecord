use std::{ffi::c_void, io, mem, ptr, slice};

use windows_sys::Win32::System::{
    Diagnostics::Debug::FlushInstructionCache,
    Memory::{
        MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE,
        PAGE_READWRITE, VirtualAlloc, VirtualFree, VirtualProtect,
    },
    SystemInformation::{GetSystemInfo, SYSTEM_INFO},
    Threading::GetCurrentProcess,
};

use crate::hook::HookError;

const STEP: usize = 2 * 1024 * 1024;
const MAX_DISTANCE: usize = 0x7fff_0000;

fn os_error() -> i32 {
    io::Error::last_os_error().raw_os_error().unwrap_or(-1)
}

fn allocation_granularity() -> usize {
    let mut information: SYSTEM_INFO = unsafe { mem::zeroed() };

    unsafe { GetSystemInfo(&mut information) };

    usize::try_from(information.dwAllocationGranularity)
        .unwrap_or(0)
        .max(64 * 1024)
}

fn allocate_at(address: usize, len: usize) -> Option<*mut u8> {
    let allocated = unsafe {
        VirtualAlloc(
            address as *const c_void,
            len,
            MEM_RESERVE | MEM_COMMIT,
            PAGE_READWRITE,
        )
    };

    if allocated as usize == address {
        Some(allocated.cast())
    } else {
        if !allocated.is_null() {
            unsafe { VirtualFree(allocated, 0, MEM_RELEASE) };
        }

        None
    }
}

fn flush(address: *const u8, len: usize) -> Result<(), HookError> {
    if unsafe { FlushInstructionCache(GetCurrentProcess(), address.cast(), len) } != 0 {
        Ok(())
    } else {
        Err(HookError::Flush {
            address: address as usize,
            errno: os_error(),
        })
    }
}

pub struct ExecBuffer {
    pointer: *mut u8,
    len: usize,
}

impl ExecBuffer {
    pub fn reserve_near(anchor: usize, capacity: usize) -> Result<Self, HookError> {
        let granularity = allocation_granularity();
        let len = capacity.max(1).next_multiple_of(granularity);
        let base = anchor & !(granularity - 1);

        for distance in (STEP..=MAX_DISTANCE).step_by(STEP) {
            let below = base
                .checked_sub(distance)
                .and_then(|address| allocate_at(address, len));

            if let Some(pointer) = below {
                return Ok(Self { pointer, len });
            }

            let above = base
                .checked_add(distance)
                .filter(|&address| address.abs_diff(anchor) <= MAX_DISTANCE)
                .and_then(|address| allocate_at(address, len));

            if let Some(pointer) = above {
                return Ok(Self { pointer, len });
            }
        }

        Err(HookError::Allocate { errno: os_error() })
    }

    pub fn as_ptr(&self) -> *const u8 {
        self.pointer
    }

    pub fn seal(&mut self, code: &[u8]) -> Result<(), HookError> {
        if code.len() > self.len {
            return Err(HookError::Allocate { errno: 8 });
        }

        unsafe { ptr::copy_nonoverlapping(code.as_ptr(), self.pointer, code.len()) };

        let mut old = 0;

        if unsafe { VirtualProtect(self.pointer.cast(), self.len, PAGE_EXECUTE_READ, &mut old) }
            == 0
        {
            return Err(HookError::Protect {
                address: self.pointer as usize,
                errno: os_error(),
            });
        }

        flush(self.pointer, code.len())
    }
}

impl Drop for ExecBuffer {
    fn drop(&mut self) {
        unsafe {
            VirtualFree(self.pointer.cast(), 0, MEM_RELEASE);
        }
    }
}

unsafe fn with_writable<T>(
    target: *mut u8,
    len: usize,
    body: impl FnOnce() -> T,
) -> Result<T, HookError> {
    if len == 0 {
        return Ok(body());
    }

    let mut old = 0;

    if unsafe { VirtualProtect(target.cast(), len, PAGE_EXECUTE_READWRITE, &mut old) } == 0 {
        return Err(HookError::Protect {
            address: target as usize,
            errno: os_error(),
        });
    }

    let outcome = body();
    let flushed = flush(target, len);
    let mut discarded = 0;

    let restored = unsafe { VirtualProtect(target.cast(), len, old, &mut discarded) };

    flushed?;

    if restored == 0 {
        return Err(HookError::Protect {
            address: target as usize,
            errno: os_error(),
        });
    }

    Ok(outcome)
}

pub unsafe fn overwrite(target: *mut u8, bytes: &[u8]) -> Result<(), HookError> {
    unsafe {
        with_writable(target, bytes.len(), || {
            ptr::copy_nonoverlapping(bytes.as_ptr(), target, bytes.len());
        })
    }
}

pub unsafe fn make_data_writable(target: *mut u8, len: usize) -> Result<(), HookError> {
    if len == 0 {
        return Ok(());
    }

    let mut old = 0;

    if unsafe { VirtualProtect(target.cast(), len, PAGE_READWRITE, &mut old) } != 0 {
        Ok(())
    } else {
        Err(HookError::Protect {
            address: target as usize,
            errno: os_error(),
        })
    }
}

pub unsafe fn write_data(target: *mut u8, bytes: &[u8]) {
    unsafe { ptr::copy_nonoverlapping(bytes.as_ptr(), target, bytes.len()) };
}

pub unsafe fn restore(target: *mut u8, original: &[u8]) -> Result<(), HookError> {
    unsafe { overwrite(target, original) }
}

pub unsafe fn read_prologue<'a>(target: *const u8, len: usize) -> &'a [u8] {
    unsafe { slice::from_raw_parts(target, len) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn executable_buffers_are_near_and_sealed_with_the_requested_bytes() {
        let anchor =
            executable_buffers_are_near_and_sealed_with_the_requested_bytes as *const () as usize;
        let code = [0x31, 0xc0, 0xc3];

        let mut buffer = ExecBuffer::reserve_near(anchor, code.len()).unwrap();

        assert!(buffer.as_ptr().addr().abs_diff(anchor) <= MAX_DISTANCE);

        buffer.seal(&code).unwrap();

        let stored = unsafe { slice::from_raw_parts(buffer.as_ptr(), code.len()) };

        assert_eq!(stored, code);
    }
}
