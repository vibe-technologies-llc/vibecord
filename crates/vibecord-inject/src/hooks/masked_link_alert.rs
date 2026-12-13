use std::{
    ffi::c_void,
    panic::{AssertUnwindSafe, catch_unwind},
    sync::atomic::{AtomicUsize, Ordering},
};

use iced_x86::{Instruction, Mnemonic, OpKind, Register};

use super::{
    link_trust::trusts_everything,
    page_links::located_opener,
    platform_icons::{decode, read_usize},
    plugin_switches,
    text_field::slot_call,
};
use crate::{
    hook::{HookError, InlineHook},
    image::{Located, MainImage},
    registry::Hook,
    scan::Pattern,
};

const ALERT_CLOSURE: &str =
    "41 57 41 56 53 48 83 ec 40 48 89 f0 48 89 fb 4c 8d 77 ? 48 8b 4f ? 48 89 e2";
const ALERT_KEY: &[u8] = b"MASKED_LINK_ALERT_V2_WARNING_WEBSITE";
const CLOSURE_DECODE: usize = 0x60;
const FORWARD_DECODE: usize = 0x30;
const BUILDER_DECODE: usize = 0x400;
const DIALOG_REACH: usize = 0x800;
const CALL_ONCE_AT: usize = 0x18;
const SCRATCH_BYTES: usize = 0x1000;

#[repr(C)]
struct RustString {
    capacity: usize,
    ptr: *const u8,
    len: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AlertSite {
    pub closure: usize,
    pub url_at: usize,
}

type ClosureFn = extern "C-unwind" fn(*mut u8, *mut c_void);
type OpenUrlFn = extern "C" fn(*mut u8, *const c_void, *const u8, usize) -> *mut u8;

static ORIGINAL: AtomicUsize = AtomicUsize::new(0);
static OPENER: AtomicUsize = AtomicUsize::new(0);
static URL_AT: AtomicUsize = AtomicUsize::new(0);

#[repr(C, align(16))]
struct Scratch([u8; SCRATCH_BYTES]);

pub fn url_field(closure: &[Instruction]) -> Option<usize> {
    closure.iter().find_map(|instruction| {
        let loads = instruction.mnemonic() == Mnemonic::Movups
            && instruction.op1_kind() == OpKind::Memory
            && instruction.memory_base() == Register::RDI
            && instruction.memory_index() == Register::None;

        loads
            .then(|| usize::try_from(instruction.memory_displacement64()).ok())
            .flatten()
    })
}

fn first_direct_call(instructions: &[Instruction]) -> Option<usize> {
    instructions.iter().find_map(|instruction| {
        let direct = instruction.mnemonic() == Mnemonic::Call
            && instruction.op0_kind() == OpKind::NearBranch64;

        direct.then(|| instruction.near_branch_target() as usize)
    })
}

fn lea_targets(instructions: &[Instruction]) -> impl Iterator<Item = usize> + '_ {
    instructions.iter().filter_map(|instruction| {
        let lea = instruction.mnemonic() == Mnemonic::Lea && instruction.is_ip_rel_memory_operand();

        lea.then(|| instruction.ip_rel_memory_address() as usize)
    })
}

fn opens_the_alert(image: &MainImage, closure: &[Instruction]) -> Option<bool> {
    let forward = read_usize(image, closure.iter().find_map(slot_call)?)?;
    let builder = first_direct_call(&decode(image.code(forward, FORWARD_DECODE)?, forward))?;
    let builder_code = decode(image.code(builder, BUILDER_DECODE)?, builder);

    let texts = image.lea_references(&image.find_data(ALERT_KEY));

    Some(lea_targets(&builder_code).any(|vtable| {
        read_usize(image, vtable + CALL_ONCE_AT).is_some_and(|dialog| {
            texts
                .iter()
                .any(|text| (dialog..dialog + DIALOG_REACH).contains(text))
        })
    }))
}

pub fn alert_site(image: &MainImage) -> Option<AlertSite> {
    let pattern: Pattern = ALERT_CLOSURE.parse().ok()?;

    let [closure] = image.find_all(&pattern)[..] else {
        return None;
    };
    let code = decode(image.code(closure, CLOSURE_DECODE)?, closure);

    if !opens_the_alert(image, &code)? {
        return None;
    }

    Some(AlertSite {
        closure,
        url_at: url_field(&code)?,
    })
}

fn open_directly(closure: *mut u8, app: *mut c_void) -> bool {
    let opener = OPENER.load(Ordering::Acquire);

    if opener == 0 || !trusts_everything() {
        return false;
    }

    let url = unsafe {
        closure
            .add(URL_AT.load(Ordering::Acquire))
            .cast::<RustString>()
            .read_unaligned()
    };

    if url.ptr.is_null() || url.len == 0 || url.len > url.capacity {
        return false;
    }

    let opened = Box::leak(Box::new(Scratch([0; SCRATCH_BYTES])));
    let open = unsafe { std::mem::transmute::<usize, OpenUrlFn>(opener) };

    open(opened.0.as_mut_ptr(), app, url.ptr, url.len);

    true
}

extern "C-unwind" fn alert_detour(closure: *mut u8, app: *mut c_void) {
    let original =
        unsafe { std::mem::transmute::<usize, ClosureFn>(ORIGINAL.load(Ordering::Acquire)) };

    if catch_unwind(AssertUnwindSafe(|| open_directly(closure, app))).unwrap_or(false) {
        return;
    }

    original(closure, app)
}

pub struct MaskedLinkAlert;

impl Hook for MaskedLinkAlert {
    fn id(&self) -> &'static str {
        "masked-link-alert"
    }

    fn summary(&self) -> &'static str {
        "opens a masked link at once instead of the Leaving Discord dialog (Always Trust)"
    }

    fn locate(&self, image: &MainImage) -> Located {
        let Some(opener) = located_opener() else {
            return Located::NotFound;
        };
        let Some(site) = alert_site(image) else {
            return Located::NotFound;
        };

        OPENER.store(opener, Ordering::Release);
        URL_AT.store(site.url_at, Ordering::Release);

        Located::At(site.closure)
    }

    unsafe fn install(&self, target: *mut u8) -> Result<InlineHook, HookError> {
        let installed = unsafe {
            InlineHook::install_with(target, alert_detour as *const u8, |trampoline| {
                ORIGINAL.store(trampoline as usize, Ordering::Release);
            })
        }?;

        plugin_switches::refresh_in_background();

        Ok(installed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bytes(hex: &str) -> Vec<u8> {
        hex.split_whitespace()
            .map(|byte| u8::from_str_radix(byte, 16).unwrap())
            .collect()
    }

    const CLOSURE: &str = "41 57 41 56 53 48 83 ec 40 48 89 f0 48 89 fb 4c 8d 77 68 48 8b 4f 48 48 89 \
         e2 48 89 4a 10 0f 10 47 38 0f 29 02 48 8b 77 60 48 8d 4c 24 20 48 89 71 10 0f 10 47 50 0f \
         29 01 44 0f b6 87 98 00 00 00 4c 8b 8f 88 00 00 00 4c 89 f7 48 89 de 50 ff b3 90 00 00 00 \
         ff 15 41 85 2c 09";

    #[test]
    fn the_link_is_the_first_string_the_closure_hands_to_the_dialog() {
        let code = bytes(CLOSURE);

        assert_eq!(url_field(&decode(&code, 0x0f7a_36fc)), Some(0x38));
        assert_eq!(
            ALERT_CLOSURE.parse::<Pattern>().unwrap().find_all(&code),
            [0]
        );
    }

    #[test]
    fn the_closure_forwards_through_one_slot() {
        let code = decode(&bytes(CLOSURE), 0x0f7a_36fc);

        assert_eq!(code.iter().find_map(slot_call), Some(0x18a6_bc98));
    }
}
