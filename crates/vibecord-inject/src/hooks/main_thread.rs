use std::{
    ffi::c_void,
    panic::{AssertUnwindSafe, catch_unwind},
    sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering},
};

use crate::{
    hook::{HookError, InlineHook},
    image::{Located, MainImage},
    registry::Hook,
    scan::Pattern,
};

const DISPATCH: &str = "53 48 89 f0 48 89 fb 48 8b 7f ? 48 83 c7 10 89 d6 48 89 c2 ff 15 ? ? ? ? \
     48 85 c0 74 02 5b c3 48 83 c3 ? 48 89 df 5b ff 25";
const MEDIUM_PRIORITY: u32 = 2;
const COMPLETED: usize = 1 << 2;
const CLOSED: usize = 1 << 3;
const LOCATION_FILE: &str = "vibecord-inject/src/hooks/main_thread.rs";

type DispatchFn = extern "C-unwind" fn(*mut c_void, *const FakeTask, u32) -> usize;

#[repr(C)]
struct PhoenixLocation {
    file: *const u8,
    len: usize,
    line: u32,
    column: u32,
}

unsafe impl Sync for PhoenixLocation {}

#[repr(C)]
struct RawWaker {
    data: usize,
    vtable: usize,
}

#[repr(C)]
struct TaskVtable {
    schedule: extern "C" fn(*const FakeTask, usize),
    drop_future: extern "C" fn(*const FakeTask),
    get_output: extern "C" fn(*const FakeTask) -> *const c_void,
    drop_ref: extern "C" fn(*const FakeTask),
    destroy: extern "C" fn(*const FakeTask),
    run: extern "C-unwind" fn(*const FakeTask) -> bool,
    clone_waker: extern "C" fn(*const FakeTask) -> RawWaker,
    layout: *const TaskLayout,
}

unsafe impl Sync for TaskVtable {}

#[repr(C)]
struct TaskLayout([usize; 8]);

#[repr(C)]
struct FakeTask {
    awaiter: [usize; 2],
    state: AtomicUsize,
    vtable: &'static TaskVtable,
    location: &'static PhoenixLocation,
    traced: [usize; 2],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum Job {
    RefreshMainWindow = 1 << 0,
}

static LOCATION: PhoenixLocation = PhoenixLocation {
    file: LOCATION_FILE.as_ptr(),
    len: LOCATION_FILE.len(),
    line: 1,
    column: 1,
};
static LAYOUT: TaskLayout = TaskLayout([0; 8]);
static VTABLE: TaskVtable = TaskVtable {
    schedule: ignore_schedule,
    drop_future: ignore,
    get_output: no_output,
    drop_ref: ignore,
    destroy: ignore,
    run: run_jobs,
    clone_waker: no_waker,
    layout: &raw const LAYOUT,
};
static TASK: FakeTask = FakeTask {
    awaiter: [0; 2],
    state: AtomicUsize::new(COMPLETED | CLOSED),
    vtable: &VTABLE,
    location: &LOCATION,
    traced: [0; 2],
};
static DISPATCHER: AtomicUsize = AtomicUsize::new(0);
static ORIGINAL: AtomicUsize = AtomicUsize::new(0);
static QUEUED: AtomicBool = AtomicBool::new(false);
static JOBS: AtomicU32 = AtomicU32::new(0);

extern "C" fn ignore_schedule(_: *const FakeTask, _: usize) {}

extern "C" fn ignore(_: *const FakeTask) {}

extern "C" fn no_output(_: *const FakeTask) -> *const c_void {
    std::ptr::null()
}

extern "C" fn no_waker(_: *const FakeTask) -> RawWaker {
    RawWaker { data: 0, vtable: 0 }
}

pub fn take_jobs(jobs: &AtomicU32) -> Vec<Job> {
    let taken = jobs.swap(0, Ordering::AcqRel);

    [Job::RefreshMainWindow]
        .into_iter()
        .filter(|job| taken & *job as u32 != 0)
        .collect()
}

extern "C-unwind" fn run_jobs(_: *const FakeTask) -> bool {
    QUEUED.store(false, Ordering::Release);

    for job in take_jobs(&JOBS) {
        let _ = catch_unwind(AssertUnwindSafe(|| match job {
            Job::RefreshMainWindow => super::frames::refresh_main_window_after_frame(),
        }));
    }

    false
}

pub fn available() -> bool {
    DISPATCHER.load(Ordering::Acquire) != 0 && ORIGINAL.load(Ordering::Acquire) != 0
}

pub fn run_on_main_thread(job: Job) -> bool {
    let dispatcher = DISPATCHER.load(Ordering::Acquire);
    let original = ORIGINAL.load(Ordering::Acquire);

    if dispatcher == 0 || original == 0 {
        return false;
    }

    JOBS.fetch_or(job as u32, Ordering::AcqRel);

    if QUEUED.swap(true, Ordering::AcqRel) {
        return true;
    }

    let dispatch = unsafe { std::mem::transmute::<usize, DispatchFn>(original) };

    dispatch(dispatcher as *mut c_void, &TASK, MEDIUM_PRIORITY);

    true
}

extern "C-unwind" fn dispatch_detour(
    dispatcher: *mut c_void,
    runnable: *const FakeTask,
    priority: u32,
) -> usize {
    let original =
        unsafe { std::mem::transmute::<usize, DispatchFn>(ORIGINAL.load(Ordering::Acquire)) };

    DISPATCHER.store(dispatcher as usize, Ordering::Release);

    original(dispatcher, runnable, priority)
}

pub struct MainThread;

impl Hook for MainThread {
    fn id(&self) -> &'static str {
        "main-thread"
    }

    fn summary(&self) -> &'static str {
        "lets vibecord's background threads run work on Phoenix's main thread (chat icon refresh)"
    }

    fn locate(&self, image: &MainImage) -> Located {
        match DISPATCH.parse::<Pattern>() {
            Ok(pattern) => image.locate(&pattern),
            Err(_) => Located::NotFound,
        }
    }

    unsafe fn install(&self, target: *mut u8) -> Result<InlineHook, HookError> {
        unsafe {
            InlineHook::install_with(target, dispatch_detour as *const u8, |trampoline| {
                ORIGINAL.store(trampoline as usize, Ordering::Release);
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use std::mem::offset_of;

    use super::*;

    #[test]
    fn the_task_matches_the_header_phoenix_reads() {
        assert_eq!(offset_of!(FakeTask, state), 0x10);
        assert_eq!(offset_of!(FakeTask, vtable), 0x18);
        assert_eq!(offset_of!(FakeTask, location), 0x20);
        assert_eq!(offset_of!(FakeTask, traced), 0x28);
        assert_eq!(offset_of!(TaskVtable, run), 0x28);
    }

    #[test]
    fn the_dispatch_pattern_matches_phoenix_s_bytes() {
        let code: Vec<u8> =
            "53 48 89 f0 48 89 fb 48 8b 7f 30 48 83 c7 10 89 d6 48 89 c2 ff 15 1e c2 8f \
             06 48 85 c0 74 02 5b c3 48 83 c3 38 48 89 df 5b ff 25 71 9e 8f 06"
                .split_whitespace()
                .map(|byte| u8::from_str_radix(byte, 16).unwrap())
                .collect();

        assert_eq!(DISPATCH.parse::<Pattern>().unwrap().find_all(&code), [0]);
    }

    #[test]
    fn queued_jobs_are_taken_once() {
        let jobs = AtomicU32::new(Job::RefreshMainWindow as u32);

        assert_eq!(take_jobs(&jobs), [Job::RefreshMainWindow]);
        assert!(take_jobs(&jobs).is_empty());
    }
}
