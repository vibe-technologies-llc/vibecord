use std::{
    collections::BTreeSet,
    ffi::c_void,
    panic::catch_unwind,
    sync::{
        OnceLock,
        atomic::{AtomicUsize, Ordering},
    },
};

use iced_x86::{Instruction, Mnemonic, OpKind, Register};

use super::{download_trust::locations_naming, platform_icons::decode, plugin_switches};
use crate::{
    hook::{HookError, InlineHook},
    image::{Located, MainImage},
    registry::Hook,
    scan::Pattern,
};

const DIALOG_SOURCE: &[u8] = b"chat/dialogs/pin_message.rs";
const SHARED_SOURCE: &[u8] = b"chat/dialogs/pin_message_shared.rs";
const DIALOG_PROLOGUE: &str =
    "41 57 41 56 41 55 41 54 53 48 81 ec ? ? ? ? 4d 89 c7 49 89 ce 49 89 d5 48 89 f3 49 89 fc";
const SHARED_PROLOGUE: &str =
    "55 41 57 41 56 41 55 41 54 53 48 81 ec ? ? ? ? 4d 89 c7 49 89 ce 89 d5 48 89 f3 49 89 fc";
const PROLOGUE_SEARCH: usize = 0x200;
const BODY_DECODE: usize = 0x400;
const BYPASS_PIN_PROMPT: &str = "bypass-pin-prompt";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PinKit {
    pub dialog: usize,
    pub shared: usize,
    pub drop_state: usize,
}

static KIT: OnceLock<Option<PinKit>> = OnceLock::new();
static DIALOG_ORIGINAL: AtomicUsize = AtomicUsize::new(0);

type DialogFn = extern "C-unwind" fn(*mut c_void, *mut c_void, usize, *mut c_void, *mut c_void);
type SharedFn = extern "C-unwind" fn(*mut c_void, *mut c_void, bool, *mut c_void, *mut c_void);
type DropFn = extern "C-unwind" fn(*mut usize);

fn function_starts(image: &MainImage, source: &[u8], prologue: &str) -> BTreeSet<usize> {
    let Ok(prologue) = prologue.parse::<Pattern>() else {
        return BTreeSet::new();
    };

    image
        .lea_references(&locations_naming(image, source))
        .into_iter()
        .filter_map(|site| {
            let (from, window) = image.code_before(site, PROLOGUE_SEARCH)?;

            Some(from + prologue.find_all(window).last()?)
        })
        .collect()
}

fn only(found: BTreeSet<usize>) -> Option<usize> {
    let mut found = found.into_iter();

    found.next().filter(|_| found.next().is_none())
}

fn stack_slot(instruction: &Instruction) -> Option<i64> {
    (instruction.memory_base() == Register::RSP && instruction.memory_index() == Register::None)
        .then(|| instruction.memory_displacement64() as i64)
}

pub fn drop_of_third_argument(instructions: &[Instruction]) -> Option<usize> {
    let slot = instructions.iter().find_map(|instruction| {
        (instruction.mnemonic() == Mnemonic::Mov
            && instruction.op0_kind() == OpKind::Memory
            && instruction.op1_register() == Register::RDX)
            .then(|| stack_slot(instruction))
            .flatten()
    })?;

    instructions.windows(2).find_map(|pair| {
        let [lea, call] = pair else {
            return None;
        };

        (lea.mnemonic() == Mnemonic::Lea
            && lea.op0_register() == Register::RDI
            && stack_slot(lea) == Some(slot)
            && call.mnemonic() == Mnemonic::Call
            && call.op0_kind() == OpKind::NearBranch64)
            .then(|| call.near_branch64() as usize)
    })
}

pub fn resolve(image: &MainImage) -> Option<PinKit> {
    let dialog = only(function_starts(image, DIALOG_SOURCE, DIALOG_PROLOGUE))?;
    let shared = only(function_starts(image, SHARED_SOURCE, SHARED_PROLOGUE))?;
    let body = image.code(dialog, BODY_DECODE)?;

    let drop_state = drop_of_third_argument(&decode(body, dialog))?;

    Some(PinKit {
        dialog,
        shared,
        drop_state,
    })
}

fn bypassing() -> bool {
    catch_unwind(|| plugin_switches::is_on(BYPASS_PIN_PROMPT)).unwrap_or(false)
}

extern "C-unwind" fn dialog_detour(
    window: *mut c_void,
    message: *mut c_void,
    state: usize,
    extra: *mut c_void,
    cx: *mut c_void,
) {
    if bypassing()
        && let Some(Some(kit)) = KIT.get()
    {
        let mut state = state;

        let drop_state: DropFn = unsafe { std::mem::transmute::<usize, DropFn>(kit.drop_state) };
        let pin: SharedFn = unsafe { std::mem::transmute::<usize, SharedFn>(kit.shared) };

        drop_state(&mut state);
        pin(window, message, true, extra, cx);

        return;
    }

    let original: DialogFn =
        unsafe { std::mem::transmute::<usize, DialogFn>(DIALOG_ORIGINAL.load(Ordering::Acquire)) };

    original(window, message, state, extra, cx)
}

pub struct PinPrompt;

impl Hook for PinPrompt {
    fn id(&self) -> &'static str {
        "pin-prompt"
    }

    fn summary(&self) -> &'static str {
        "pins and unpins from the message menu without the confirmation dialog (Bypass Pin Prompt)"
    }

    fn locate(&self, image: &MainImage) -> Located {
        KIT.get_or_init(|| resolve(image))
            .map_or(Located::NotFound, |kit| Located::At(kit.dialog))
    }

    unsafe fn install(&self, target: *mut u8) -> Result<InlineHook, HookError> {
        let installed = unsafe {
            InlineHook::install_with(target, dialog_detour as *const u8, |trampoline| {
                DIALOG_ORIGINAL.store(trampoline as usize, Ordering::Release);
            })
        }?;

        plugin_switches::refresh_in_background();

        Ok(installed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const AT: usize = 0x1000;

    #[test]
    fn finds_the_drop_of_the_spilled_third_argument() {
        let code = [
            0x48, 0x89, 0x54, 0x24, 0x08, 0x48, 0x8d, 0x7c, 0x24, 0x10, 0xe8, 0x00, 0x00, 0x00,
            0x00, 0x48, 0x8d, 0x7c, 0x24, 0x08, 0xe8, 0x10, 0x00, 0x00, 0x00,
        ];

        let found = drop_of_third_argument(&decode(&code, AT));

        assert_eq!(found, Some(AT + code.len() + 0x10));
    }

    #[test]
    fn needs_the_spill_to_find_a_drop() {
        let code = [0x48, 0x8d, 0x7c, 0x24, 0x08, 0xe8, 0x10, 0x00, 0x00, 0x00];

        assert_eq!(drop_of_third_argument(&decode(&code, AT)), None);
    }
}
