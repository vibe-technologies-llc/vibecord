use std::{
    ffi::c_void,
    panic::catch_unwind,
    sync::{
        OnceLock,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use super::{asm::read_word, ffi::function};
use crate::{
    hooks::page_links::window_refresh,
    image::{Located, MainImage},
    parts::Part,
    scan::Pattern,
};

const ENQUEUE_FRAME: &str = "4c 8b a3 ? ? ? ? 49 83 7c 24 10 00 0f 85 ? ? ? ? \
    49 c7 44 24 10 ff ff ff ff ff 15 ? ? ? ? bf 0c 00 00 00 be 04 00 00 00 ff 15 ? ? ? ? \
    48 85 c0 0f 84 ? ? ? ? 49 89 c7 44 89 30 89 68 04 44 89 68 08 \
    4d 8b 74 24 28 4d 3b 74 24 18 75 0b 49 8d 7c 24 18 ff 15 ? ? ? ? 49 8b 44 24 20 \
    4c 89 f1 48 c1 e1 04 4c 89 3c 08 48 8d 15 ? ? ? ? 48 89 54 08 08 49 ff c6 \
    4d 89 74 24 28 49 ff 44 24 10 48 8b bb ? ? ? ? 48 8b 83 ? ? ? ? ff 90 ? ? ? ? \
    48 81 c3 ? ? ? ? 48 89 df 48 83 c4 08 5b 41 5c 41 5d 41 5e 41 5f 5d ff 25";

const ARRIVAL_AWAITED_FOR: Duration = Duration::from_secs(2);
const QUEUE_AT: usize = 0x03;
const ALLOC_CALL: usize = 0x2c;
const GROW_CALL: usize = 0x59;
const PLATFORM_AT: usize = 0x8b;
const PLATFORM_VTABLE_AT: usize = 0x92;
const SCHEDULE_AT: usize = 0x98;
const INVALIDATOR_AT: usize = 0x9f;
const WAKE_JUMP: usize = 0xb4;
pub const SLOT_DISPLACEMENT_AT: usize = 2;
pub const CALL_LEN: usize = 6;

type Alloc = extern "C-unwind" fn(usize, usize) -> *mut u8;
type Grow = extern "C-unwind" fn(*mut CallbackVec);
pub type WindowFn = extern "C-unwind" fn(*mut c_void);

#[derive(Clone, Copy)]
pub struct Frames {
    queue: usize,
    platform: usize,
    schedule: usize,
    invalidator: usize,
    allocate: Alloc,
    grow: Grow,
    wake: WindowFn,
    pub refresh: WindowFn,
}

#[repr(C)]
struct Queue {
    strong: usize,
    weak: usize,
    borrow: isize,
    callbacks: CallbackVec,
}

#[repr(C)]
struct CallbackVec {
    capacity: usize,
    data: *mut Callback,
    len: usize,
}

#[repr(C)]
struct Callback {
    data: *mut u8,
    vtable: *const c_void,
}

#[repr(C)]
pub struct FrameCallback<T: 'static> {
    drop: Option<extern "C-unwind" fn(*mut T)>,
    size: usize,
    align: usize,
    call: extern "C-unwind" fn(*const T, *mut c_void, *mut c_void),
}

impl<T> FrameCallback<T> {
    pub const fn new(call: extern "C-unwind" fn(*const T, *mut c_void, *mut c_void)) -> Self {
        Self {
            drop: None,
            size: size_of::<T>(),
            align: align_of::<T>(),
            call,
        }
    }
}

struct QueueBorrow(*mut isize);

impl Drop for QueueBorrow {
    fn drop(&mut self) {
        unsafe { self.0.write(0) };
    }
}

static FRAMES: OnceLock<Frames> = OnceLock::new();
static MAIN_WINDOW: AtomicUsize = AtomicUsize::new(0);
static ARRIVAL: FrameCallback<Arrival> = FrameCallback::new(look_for_arrival);
static REFRESH_ONCE: FrameCallback<u8> = FrameCallback::new(refresh_once);

pub fn called_through_slot(image: &MainImage, call: usize) -> Option<usize> {
    let displacement = image.code(call + SLOT_DISPLACEMENT_AT, 4)?;
    let displacement = i32::from_le_bytes(displacement.try_into().ok()?);
    let slot = (call + CALL_LEN).wrapping_add_signed(displacement as isize);

    read_word(image, slot)
}

pub fn publish(frames: Frames) {
    let _ = FRAMES.set(frames);
}

pub fn resolved() -> Option<&'static Frames> {
    FRAMES.get()
}

pub fn remember_main_window(window: *mut c_void) {
    if !window.is_null() {
        MAIN_WINDOW.store(window as usize, Ordering::Release);
    }
}

pub fn refresh_main_window_after_frame() {
    let window = MAIN_WINDOW.load(Ordering::Acquire) as *mut c_void;

    if let Some(frames) = resolved() {
        let _ = catch_unwind(|| unsafe { frames.enqueue(window, &REFRESH_ONCE, 0) });
    }
}

extern "C-unwind" fn refresh_once(_: *const u8, window: *mut c_void, _app: *mut c_void) {
    if let Some(frames) = resolved() {
        let _ = catch_unwind(|| (frames.refresh)(window));
    }
}

#[derive(Clone, Copy)]
struct Arrival {
    has_arrived: fn() -> bool,
    until: Instant,
}

pub fn refresh_on_arrival(window: *mut c_void, has_arrived: fn() -> bool) {
    let arrival = Arrival {
        has_arrived,
        until: Instant::now() + ARRIVAL_AWAITED_FOR,
    };

    if let Some(frames) = resolved() {
        let _ = catch_unwind(|| unsafe { frames.enqueue(window, &ARRIVAL, arrival) });
    }
}

extern "C-unwind" fn look_for_arrival(
    arrival: *const Arrival,
    window: *mut c_void,
    _app: *mut c_void,
) {
    let _ = catch_unwind(|| {
        let arrival = unsafe { arrival.read() };
        let Some(frames) = resolved() else {
            return;
        };

        if (arrival.has_arrived)() {
            (frames.refresh)(window);
        } else if Instant::now() < arrival.until {
            unsafe { frames.enqueue(window, &ARRIVAL, arrival) };
        }
    });
}

impl Frames {
    pub fn resolve(image: &MainImage) -> Option<Self> {
        let shape = ENQUEUE_FRAME.parse::<Pattern>().ok()?;
        let Located::At(site) = image.locate(&shape) else {
            return None;
        };
        let Located::At(refresh) = window_refresh(image) else {
            return None::<Self>.part("Window::refresh");
        };
        let offset = |at| {
            let bytes = image.code(site + at, 4)?;

            usize::try_from(i32::from_le_bytes(bytes.try_into().ok()?)).ok()
        };
        let target = |at| {
            let target = called_through_slot(image, site + at)?;

            image.code(target, 1).map(|_| target)
        };

        let platform = offset(PLATFORM_AT)?;

        if offset(PLATFORM_VTABLE_AT)? != platform + size_of::<usize>() {
            return None;
        }

        Some(Self {
            queue: offset(QUEUE_AT)?,
            platform,
            schedule: offset(SCHEDULE_AT)?,
            invalidator: offset(INVALIDATOR_AT)?,
            allocate: function::<Alloc>(target(ALLOC_CALL)?),
            grow: function::<Grow>(target(GROW_CALL)?),
            wake: function::<WindowFn>(target(WAKE_JUMP)?),
            refresh: function::<WindowFn>(refresh),
        })
    }

    pub fn allocate(&self, size: usize, align: usize) -> *mut u8 {
        (self.allocate)(size, align)
    }

    pub unsafe fn enqueue<T: Copy>(
        &self,
        window: *mut c_void,
        callback: &'static FrameCallback<T>,
        value: T,
    ) {
        if window.is_null() {
            return;
        }

        let vtable = (callback as *const FrameCallback<T>).cast::<c_void>();

        unsafe {
            let queue = window.byte_add(self.queue).cast::<*mut Queue>().read();
            let borrow = &raw mut (*queue).borrow;

            if borrow.read() != 0 {
                return;
            }

            borrow.write(-1);

            let guard = QueueBorrow(borrow);
            let callbacks = &mut (*queue).callbacks;

            for index in 0..callbacks.len {
                let queued = &*callbacks.data.add(index);

                if queued.vtable == vtable {
                    queued.data.cast::<T>().write(value);
                    return;
                }
            }

            let data = (self.allocate)(callback.size, callback.align);

            if data.is_null() {
                return;
            }

            if callbacks.len == callbacks.capacity {
                (self.grow)(callbacks);
            }

            data.cast::<T>().write(value);
            callbacks
                .data
                .add(callbacks.len)
                .write(Callback { data, vtable });
            callbacks.len += 1;
            drop(guard);

            let [platform, platform_vtable] =
                window.byte_add(self.platform).cast::<[usize; 2]>().read();
            let schedule = (platform_vtable as *const u8)
                .add(self.schedule)
                .cast::<WindowFn>()
                .read();

            schedule(platform as *mut c_void);
            (self.wake)(window.byte_add(self.invalidator));
        }
    }
}
