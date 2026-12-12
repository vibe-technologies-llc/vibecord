use std::ffi::c_void;

use super::{Tick, called_through_slot, redraw_tick};
use crate::{
    hooks::page_links::window_refresh,
    image::{Located, MainImage},
    scan::Pattern,
};

const ENQUEUE_FRAME: &str = "4c 8b a3 ? ? ? ? 49 83 7c 24 10 00 0f 85 ? ? ? ? \
    49 c7 44 24 10 ff ff ff ff ff 15 ? ? ? ? bf 0c 00 00 00 be 04 00 00 00 ff 15 ? ? ? ? \
    48 85 c0 0f 84 ? ? ? ? 49 89 c7 44 89 30 89 68 04 44 89 68 08 \
    4d 8b 74 24 28 4d 3b 74 24 18 75 0b 49 8d 7c 24 18 ff 15 ? ? ? ? 49 8b 44 24 20 \
    4c 89 f1 48 c1 e1 04 4c 89 3c 08 48 8d 15 ? ? ? ? 48 89 54 08 08 49 ff c6 \
    4d 89 74 24 28 49 ff 44 24 10 48 8b bb ? ? ? ? 48 8b 83 ? ? ? ? ff 90 ? ? ? ? \
    48 81 c3 ? ? ? ? 48 89 df 48 83 c4 08 5b 41 5c 41 5d 41 5e 41 5f 5d ff 25";

const QUEUE_AT: usize = 0x03;
const ALLOC_CALL: usize = 0x2c;
const GROW_CALL: usize = 0x59;
const PLATFORM_AT: usize = 0x8b;
const PLATFORM_VTABLE_AT: usize = 0x92;
const SCHEDULE_AT: usize = 0x98;
const INVALIDATOR_AT: usize = 0x9f;
const WAKE_JUMP: usize = 0xb4;

type Alloc = extern "C-unwind" fn(usize, usize) -> *mut Tick;
type Grow = extern "C-unwind" fn(*mut CallbackVec);
type WindowFn = extern "C-unwind" fn(*mut c_void);

pub(super) struct Frames {
    queue: usize,
    platform: usize,
    schedule: usize,
    invalidator: usize,
    allocate: Alloc,
    grow: Grow,
    wake: WindowFn,
    pub(super) refresh: WindowFn,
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
    tick: *mut Tick,
    vtable: *const CallbackVtable,
}

#[repr(C)]
struct CallbackVtable {
    drop: Option<extern "C-unwind" fn(*mut Tick)>,
    size: usize,
    align: usize,
    call: extern "C-unwind" fn(*const Tick, *mut c_void, *mut c_void),
}

static CALLBACK: CallbackVtable = CallbackVtable {
    drop: None,
    size: size_of::<Tick>(),
    align: align_of::<Tick>(),
    call: redraw_tick,
};

struct QueueBorrow(*mut isize);

impl Drop for QueueBorrow {
    fn drop(&mut self) {
        unsafe { self.0.write(0) };
    }
}

impl Frames {
    pub(super) fn resolve(image: &MainImage) -> Option<Self> {
        let shape = ENQUEUE_FRAME.parse::<Pattern>().ok()?;
        let Located::At(site) = image.locate(&shape) else {
            return None;
        };
        let Located::At(refresh) = window_refresh(image) else {
            return None;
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
            allocate: unsafe { std::mem::transmute::<usize, Alloc>(target(ALLOC_CALL)?) },
            grow: unsafe { std::mem::transmute::<usize, Grow>(target(GROW_CALL)?) },
            wake: unsafe { std::mem::transmute::<usize, WindowFn>(target(WAKE_JUMP)?) },
            refresh: unsafe { std::mem::transmute::<usize, WindowFn>(refresh) },
        })
    }

    pub(super) unsafe fn enqueue(&self, window: *mut c_void, tick: Tick) {
        if window.is_null() {
            return;
        }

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
                let callback = &*callbacks.data.add(index);
                if callback.vtable == &raw const CALLBACK {
                    callback.tick.write(tick);
                    return;
                }
            }

            let data = (self.allocate)(CALLBACK.size, CALLBACK.align);

            if data.is_null() {
                return;
            }
            if callbacks.len == callbacks.capacity {
                (self.grow)(callbacks);
            }
            data.write(tick);
            callbacks.data.add(callbacks.len).write(Callback {
                tick: data,
                vtable: &CALLBACK,
            });
            callbacks.len += 1;
            drop(guard);

            let [platform, vtable] = window.byte_add(self.platform).cast::<[usize; 2]>().read();
            let schedule = (vtable as *const u8)
                .add(self.schedule)
                .cast::<WindowFn>()
                .read();

            schedule(platform as *mut c_void);
            (self.wake)(window.byte_add(self.invalidator));
        }
    }
}
