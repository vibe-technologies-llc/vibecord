use std::{
    ffi::c_void,
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{
        OnceLock,
        atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering},
    },
};

#[cfg(windows)]
use iced_x86::{Mnemonic, OpKind};
use tracing::debug;

use super::{
    ffi::Original,
    kits::Kits,
    task_layout::{CLOSED, COMPLETED, TASK_WORDS, TaskLayout, VTABLE_WORDS},
};
use crate::{
    hook::{HookError, InlineHook},
    image::{Located, MainImage},
    registry::{Found, Hook},
    scan::Pattern,
};

#[cfg(not(windows))]
const DISPATCH: &str = "53 48 89 f0 48 89 fb 48 8b 7f ? 48 83 c7 10 89 d6 48 89 c2 ff 15 ? ? ? ? \
     48 85 c0 74 02 5b c3 48 83 c3 ? 48 89 df 5b ff 25";
#[cfg(windows)]
const WINDOWS_DISPATCH_SOURCE: &[u8] = b"gpui_platform_windows/src/dispatcher.rs";
#[cfg(windows)]
const WINDOWS_DISPATCH: &str = "56 48 83 ec ? 48 89 d0 48 89 ce 48 8b 09 48 83 c1 10 \
     44 89 c2 49 89 c0 e8 ? ? ? ? 48 85 c0 74 ? 48 83 c4 ? 5e c3 48 89 f1 \
     48 83 c4 ? 5e e9";
#[cfg(windows)]
const WINDOWS_POST_WAKE: &str = "55 41 57 41 56 41 55 41 54 56 57 53 48 83 ec ? 48 8d 6c 24 ? \
     48 c7 45 ? fe ff ff ff 40 b6 01 b0 01 86 41 20 84 c0 74 ? 31 f6 eb ? \
     48 8b 41 10 48 89 cf 4c 8b 41 18 48 89 c1 ba 02 04 00 00 45 31 c9 ff 15";
const MEDIUM_PRIORITY: u32 = 2;
const LOCATION_FILE: &str = "vibecord-inject/src/hooks/main_thread.rs";

#[cfg(not(windows))]
type DispatchFn = extern "C-unwind" fn(*mut c_void, *const Task, u32) -> usize;
#[cfg(windows)]
type DispatchFn = extern "C-unwind" fn(*mut c_void, *const Task, u32);

#[repr(C)]
struct PhoenixLocation {
    file: *const u8,
    len: usize,
    line: u32,
    column: u32,
}

unsafe impl Sync for PhoenixLocation {}

#[repr(C)]
struct Nothing([usize; 2]);

#[repr(C)]
struct Task([AtomicUsize; TASK_WORDS]);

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
static TASK: OnceLock<Task> = OnceLock::new();
static DISPATCHER: AtomicUsize = AtomicUsize::new(0);
static ORIGINAL: Original<DispatchFn> = Original::new();
static QUEUED: AtomicBool = AtomicBool::new(false);
static JOBS: AtomicU32 = AtomicU32::new(0);

extern "C" fn ignore(_: *const Task) -> Nothing {
    Nothing([0; 2])
}

impl Task {
    fn laid_out(layout: TaskLayout) -> Self {
        let mut vtable = [ignore as *const () as usize; VTABLE_WORDS];
        let mut words = [0; TASK_WORDS];

        vtable[layout.run] = run_jobs as *const () as usize;
        words[layout.state] = COMPLETED | CLOSED;
        words[layout.vtable] = Box::leak(Box::new(vtable)).as_ptr() as usize;
        words[layout.location] = &raw const LOCATION as usize;

        Self(words.map(AtomicUsize::new))
    }
}

pub fn take_jobs(jobs: &AtomicU32) -> Vec<Job> {
    let taken = jobs.swap(0, Ordering::AcqRel);

    [Job::RefreshMainWindow]
        .into_iter()
        .filter(|job| taken & *job as u32 != 0)
        .collect()
}

extern "C-unwind" fn run_jobs(_: *const Task) -> bool {
    QUEUED.store(false, Ordering::Release);

    for job in take_jobs(&JOBS) {
        let _ = catch_unwind(AssertUnwindSafe(|| match job {
            Job::RefreshMainWindow => super::frames::refresh_main_window_after_frame(),
        }));
    }

    false
}

#[cfg(windows)]
fn windows_dispatch(image: &MainImage) -> Located {
    let Ok(dispatch) = WINDOWS_DISPATCH.parse::<Pattern>() else {
        return Located::NotFound;
    };
    let Ok(post_wake) = WINDOWS_POST_WAKE.parse::<Pattern>() else {
        return Located::NotFound;
    };

    if image.find_data(WINDOWS_DISPATCH_SOURCE).is_empty() {
        return Located::NotFound;
    }

    let candidates: Vec<usize> = image
        .find_all(&dispatch)
        .into_iter()
        .filter(|&entry| {
            let Some(function) = image.function_at(entry) else {
                return false;
            };

            if function.start != entry
                || !image
                    .code(entry, dispatch.len())
                    .is_some_and(|code| dispatch.matches(code))
            {
                return false;
            }

            let Some(instructions) = image.function_code(entry) else {
                return false;
            };
            let mut jumps = instructions.iter().filter(|instruction| {
                instruction.mnemonic() == Mnemonic::Jmp
                    && instruction.op0_kind() == OpKind::NearBranch64
            });

            let Some(tail) = jumps.next() else {
                return false;
            };

            jumps.next().is_none()
                && tail.ip() as usize == entry + dispatch.len() - 1
                && image
                    .code(tail.near_branch64() as usize, post_wake.len())
                    .is_some_and(|code| post_wake.matches(code))
        })
        .collect();

    match candidates.as_slice() {
        [entry] => Located::At(*entry),
        [] => Located::NotFound,
        _ => Located::Ambiguous,
    }
}

pub fn available() -> bool {
    DISPATCHER.load(Ordering::Acquire) != 0 && ORIGINAL.is_set()
}

pub fn run_on_main_thread(job: Job) -> bool {
    let dispatcher = DISPATCHER.load(Ordering::Acquire);
    let original = ORIGINAL.is_set().then(|| ORIGINAL.get());

    let Some(task) = TASK.get() else {
        return false;
    };

    let Some(dispatch) = original.filter(|_| dispatcher != 0) else {
        return false;
    };

    JOBS.fetch_or(job as u32, Ordering::AcqRel);

    if QUEUED.swap(true, Ordering::AcqRel) {
        return true;
    }

    dispatch(dispatcher as *mut c_void, task, MEDIUM_PRIORITY);

    true
}

#[cfg(not(windows))]
extern "C-unwind" fn dispatch_detour(
    dispatcher: *mut c_void,
    runnable: *const Task,
    priority: u32,
) -> usize {
    let original = ORIGINAL.get();

    DISPATCHER.store(dispatcher as usize, Ordering::Release);

    original(dispatcher, runnable, priority)
}

#[cfg(windows)]
extern "C-unwind" fn dispatch_detour(
    dispatcher: *mut c_void,
    runnable: *const Task,
    priority: u32,
) {
    let original = ORIGINAL.get();

    DISPATCHER.store(dispatcher as usize, Ordering::Release);

    original(dispatcher, runnable, priority);
}

pub struct MainThread;

impl Hook for MainThread {
    fn id(&self) -> &'static str {
        "main-thread"
    }

    fn summary(&self) -> &'static str {
        "lets vibecord's background threads run work on Phoenix's main thread (chat icon refresh)"
    }

    fn locate(&self, image: &MainImage, _kits: &Kits, found: &mut Found) -> Located {
        let Some(layout) = TaskLayout::resolve(image) else {
            return Located::NotFound;
        };

        #[cfg(windows)]
        let dispatch = windows_dispatch(image);
        #[cfg(not(windows))]
        let dispatch = match DISPATCH.parse::<Pattern>() {
            Ok(pattern) => image.locate(&pattern),
            Err(_) => Located::NotFound,
        };

        if matches!(dispatch, Located::At(_)) {
            debug!(?layout, "the client's tasks are laid out");
            found.keep(layout);
        }

        dispatch
    }

    unsafe fn install(
        &self,
        target: *mut u8,
        _kits: &Kits,
        found: &Found,
    ) -> Result<InlineHook, HookError> {
        let Some(&layout) = found.get::<TaskLayout>() else {
            return Err(HookError::Unresolved { ip: target as u64 });
        };

        TASK.get_or_init(|| Task::laid_out(layout));

        unsafe {
            InlineHook::install_with(target, dispatch_detour as *const u8, |trampoline| {
                ORIGINAL.set(trampoline as usize);
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LAYOUT: TaskLayout = TaskLayout {
        state: 1,
        vtable: 0,
        location: 5,
        run: 4,
    };

    #[test]
    fn a_task_is_written_where_the_client_reads_it() {
        let Task(words) = Task::laid_out(LAYOUT);

        let word = |at: usize| words[at].load(Ordering::Relaxed);
        let vtable = unsafe { *(word(LAYOUT.vtable) as *const [usize; VTABLE_WORDS]) };

        assert_eq!(word(LAYOUT.state), COMPLETED | CLOSED);
        assert_eq!(word(LAYOUT.location), &raw const LOCATION as usize);
        assert_eq!(vtable[LAYOUT.run], run_jobs as *const () as usize);
        assert!(vtable.iter().all(|entry| *entry != 0));
    }

    #[cfg(not(windows))]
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
