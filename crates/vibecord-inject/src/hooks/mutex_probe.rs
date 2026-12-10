use std::{
    ffi::{CString, c_int, c_void},
    fs,
    path::PathBuf,
    sync::atomic::{AtomicU64, AtomicUsize, Ordering},
};

use crate::{
    hook::{HookError, InlineHook},
    image::{Located, MainImage},
    registry::Hook,
    status::STATUS_PATH_ENV,
};

const SYMBOL: &str = "pthread_mutex_lock";
const SAMPLE_EVERY: u64 = 1_000_000;

static TRAMPOLINE: AtomicUsize = AtomicUsize::new(0);
static CALLS: AtomicU64 = AtomicU64::new(0);

type LockFn = extern "C" fn(*mut c_void) -> c_int;

extern "C" fn detour(mutex: *mut c_void) -> c_int {
    let count = CALLS.fetch_add(1, Ordering::Relaxed) + 1;

    if count == 1 || count.is_multiple_of(SAMPLE_EVERY) {
        record(count);
    }

    let original: LockFn =
        unsafe { std::mem::transmute::<usize, LockFn>(TRAMPOLINE.load(Ordering::Acquire)) };

    original(mutex)
}

fn record(count: u64) {
    if let Some(status) = std::env::var_os(STATUS_PATH_ENV) {
        let path = PathBuf::from(status).with_file_name("probe-mutex-lock.fired");
        let _ = fs::write(path, format!("pthread_mutex_lock: {count} calls\n"));
    }
}

pub struct MutexProbe;

impl Hook for MutexProbe {
    fn id(&self) -> &'static str {
        "mutex-probe"
    }

    fn summary(&self) -> &'static str {
        "diagnostic: counts pthread_mutex_lock to confirm a hot in-client hook runs"
    }

    fn locate(&self, _image: &MainImage) -> Located {
        let Ok(symbol) = CString::new(SYMBOL) else {
            return Located::NotFound;
        };

        let address = unsafe { libc::dlsym(libc::RTLD_DEFAULT, symbol.as_ptr()) };

        if address.is_null() {
            Located::NotFound
        } else {
            Located::At(address as usize)
        }
    }

    unsafe fn install(&self, target: *mut u8) -> Result<InlineHook, HookError> {
        unsafe {
            InlineHook::install_with(target, detour as *const () as *const u8, |trampoline| {
                TRAMPOLINE.store(trampoline as usize, Ordering::Release);
            })
        }
    }
}
