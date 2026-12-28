use std::{
    cell::Cell,
    collections::HashSet,
    ffi::c_void,
    marker::PhantomData,
    sync::atomic::{AtomicUsize, Ordering},
    thread::LocalKey,
};

use parking_lot::Mutex;

pub const SCRATCH_BYTES: usize = 0x1000;
pub const SHARED_FOREVER: usize = 1 << 40;

#[repr(C, align(16))]
pub struct Scratch<const BYTES: usize = SCRATCH_BYTES>([u8; BYTES]);

impl Scratch {
    pub fn new() -> Box<Self> {
        Self::zeroed()
    }
}

impl<const BYTES: usize> Scratch<BYTES> {
    pub fn zeroed() -> Box<Self> {
        Box::new(Self([0; BYTES]))
    }

    pub fn at(&mut self) -> *mut u8 {
        self.0.as_mut_ptr()
    }

    pub fn put(&mut self, at: usize, bytes: &[u8]) {
        self.0[at..at + bytes.len()].copy_from_slice(bytes);
    }
}

pub type Click<D = usize> = extern "C-unwind" fn(*const D, *const c_void, *mut c_void, *mut c_void);

#[repr(C)]
pub struct ClickVtable<D = usize> {
    drop: extern "C" fn(*mut D),
    size: usize,
    align: usize,
    call_once: Click<D>,
    call_mut: Click<D>,
    call: Click<D>,
}

impl<D> ClickVtable<D> {
    pub const fn new(handler: Click<D>) -> Self {
        Self::laid_out(handler, size_of::<usize>(), align_of::<usize>())
    }

    pub const fn zero_sized(handler: Click<D>) -> Self {
        Self::laid_out(handler, 0, 1)
    }

    const fn laid_out(handler: Click<D>, size: usize, align: usize) -> Self {
        Self {
            drop: keep::<D>,
            size,
            align,
            call_once: handler,
            call_mut: handler,
            call: handler,
        }
    }
}

pub extern "C" fn keep<D>(_: *mut D) {}

#[repr(C)]
pub struct Shared<T> {
    pub strong: usize,
    pub weak: usize,
    pub value: T,
}

pub fn leaked_handler<T>(data: T) -> &'static mut Shared<T> {
    Box::leak(Box::new(Shared {
        strong: SHARED_FOREVER,
        weak: SHARED_FOREVER,
        value: data,
    }))
}

pub fn function<T: Copy>(address: usize) -> T {
    const { assert!(size_of::<T>() == size_of::<usize>()) };

    unsafe { std::mem::transmute_copy::<usize, T>(&address) }
}

pub struct Original<F> {
    address: AtomicUsize,
    kind: PhantomData<fn() -> F>,
}

impl<F: Copy> Original<F> {
    pub const fn new() -> Self {
        const { assert!(size_of::<F>() == size_of::<usize>()) };

        Self {
            address: AtomicUsize::new(0),
            kind: PhantomData,
        }
    }

    pub fn set(&self, address: usize) {
        self.address.store(address, Ordering::Release);
    }

    pub fn is_set(&self) -> bool {
        self.address.load(Ordering::Acquire) != 0
    }

    pub fn get(&self) -> F {
        function(self.address.load(Ordering::Acquire))
    }
}

pub struct Interner {
    limit: usize,
    known: Mutex<Option<HashSet<&'static str>>>,
}

impl Interner {
    pub const fn new(limit: usize) -> Self {
        Self {
            limit,
            known: Mutex::new(None),
        }
    }

    pub fn get(&self, text: &str) -> Option<&'static str> {
        let mut known = self.known.lock();

        let known = known.get_or_insert_with(HashSet::new);

        if let Some(found) = known.get(text) {
            return Some(found);
        }

        if known.len() >= self.limit {
            return None;
        }

        let leaked: &'static str = Box::leak(text.to_owned().into_boxed_str());

        known.insert(leaked);

        Some(leaked)
    }
}

pub struct ScopedCell<T: Copy + 'static> {
    cell: &'static LocalKey<Cell<T>>,
    previous: T,
}

impl<T: Copy + 'static> ScopedCell<T> {
    pub fn enter(cell: &'static LocalKey<Cell<T>>, value: T) -> Self {
        Self {
            cell,
            previous: cell.replace(value),
        }
    }
}

impl<T: Copy + 'static> Drop for ScopedCell<T> {
    fn drop(&mut self) {
        self.cell.set(self.previous);
    }
}

macro_rules! frame_entry {
    ($name:ident, [$($before:literal),*], $register:ident, $detour:ident) => {
        #[unsafe(naked)]
        extern "C" fn $name() {
            std::arch::naked_asm!(
                $($before,)*
                concat!("lea ", stringify!($register), ", [rsp + 8]"),
                "jmp {detour}",
                detour = sym $detour,
            )
        }
    };
}

pub(super) use frame_entry;

#[cfg(test)]
mod tests {
    use super::*;

    type Doubler = fn(u32) -> u32;

    fn double(value: u32) -> u32 {
        value * 2
    }

    #[test]
    fn an_original_is_unset_until_stored_and_then_callable() {
        let original = Original::<Doubler>::new();

        assert!(!original.is_set());

        original.set(double as Doubler as usize);

        assert!(original.is_set());
        assert_eq!(original.get()(4), 8);
    }

    #[test]
    fn an_interner_hands_out_one_copy_until_it_is_full() {
        let interner = Interner::new(2);
        let copy = String::from("first");

        let first = interner.get("first").unwrap();
        let again = interner.get(&copy).unwrap();
        let second = interner.get("second").unwrap();

        assert!(std::ptr::eq(first, again));
        assert_eq!(second, "second");
        assert_eq!(interner.get("third"), None);
        assert_eq!(interner.get("first"), Some("first"));
    }

    thread_local! {
        static SCOPED: Cell<u32> = const { Cell::new(1) };
    }

    #[test]
    fn a_scoped_cell_restores_the_previous_value_even_when_unwinding() {
        {
            let _outer = ScopedCell::enter(&SCOPED, 2);
            let unwound = std::panic::catch_unwind(|| {
                let _inner = ScopedCell::enter(&SCOPED, 3);

                assert_eq!(SCOPED.get(), 3);

                std::panic::resume_unwind(Box::new(()));
            });

            assert!(unwound.is_err());
            assert_eq!(SCOPED.get(), 2);
        }

        assert_eq!(SCOPED.get(), 1);
    }

    #[test]
    fn scratch_space_is_zeroed_and_aligned() {
        let mut default = Scratch::new();
        let mut small = Scratch::<0x40>::zeroed();

        small.put(2, &[1, 2]);

        assert_eq!(default.at() as usize % 16, 0);
        assert_eq!(small.at() as usize % 16, 0);
        assert_eq!(default.0, [0; SCRATCH_BYTES]);
        assert_eq!(small.0[..5], [0, 0, 1, 2, 0]);
    }
}
