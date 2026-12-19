use std::{
    collections::BTreeSet,
    ffi::c_void,
    panic::catch_unwind,
    sync::{
        OnceLock,
        atomic::{AtomicUsize, Ordering, fence},
    },
};

use iced_x86::{Instruction, Mnemonic, OpKind, Register};

use super::{
    asm::{decode_at, last_before, read_word, saved_registers_start},
    download_trust::locations_naming,
    plugin_switches,
};
use crate::{
    hook::{HookError, InlineHook},
    image::{Located, MainImage},
    parts::Part,
    registry::Hook,
    scan::Pattern,
};

const DIALOG_SOURCE: &[u8] = b"chat/dialogs/pin_message.rs";
const SHARED_SOURCE: &[u8] = b"chat/dialogs/pin_message_shared.rs";
const FRAME_SETUP: &str = "53 48 81 ec";
const PROLOGUE_SEARCH: usize = 0x200;
const ENTRY_DECODE: usize = 0x80;
const BODY_DECODE: usize = 0x400;
const BYPASS_PIN_PROMPT: &str = "bypass-pin-prompt";
const KEPT_ARGUMENTS: [Register; 4] = [Register::RDI, Register::RSI, Register::RCX, Register::R8];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StateDrop {
    Whole(usize),
    CountThenSlow { slow: usize, atomic: bool },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PinKit {
    pub dialog: usize,
    pub shared: usize,
    pub drop_state: StateDrop,
}

static KIT: OnceLock<Option<PinKit>> = OnceLock::new();
static DIALOG_ORIGINAL: AtomicUsize = AtomicUsize::new(0);

type DialogFn = extern "C-unwind" fn(*mut c_void, *mut c_void, usize, *mut c_void, *mut c_void);
type SharedFn = extern "C-unwind" fn(*mut c_void, *mut c_void, bool, *mut c_void, *mut c_void);
type DropFn = extern "C-unwind" fn(*mut usize);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ThirdArgument {
    Word,
    Flag,
}

fn entry_before(image: &MainImage, site: usize) -> Option<usize> {
    let setup = FRAME_SETUP.parse::<Pattern>().ok()?;
    let frame = last_before(image, site, PROLOGUE_SEARCH, &setup)?;
    let (from, code) = image.code_before(frame, PROLOGUE_SEARCH)?;

    Some(from + saved_registers_start(code, code.len()))
}

pub fn takes_arguments(entry: &[Instruction], third: ThirdArgument) -> bool {
    let moves: Vec<Register> = entry
        .iter()
        .take_while(|instruction| instruction.mnemonic() != Mnemonic::Call)
        .filter(|instruction| {
            instruction.mnemonic() == Mnemonic::Mov
                && instruction.op0_kind() == OpKind::Register
                && instruction.op1_kind() == OpKind::Register
        })
        .map(Instruction::op1_register)
        .collect();

    let third = match third {
        ThirdArgument::Word => Register::RDX,
        ThirdArgument::Flag => Register::EDX,
    };

    KEPT_ARGUMENTS
        .iter()
        .chain([&third])
        .all(|argument| moves.contains(argument))
}

fn function_starts(image: &MainImage, source: &[u8], third: ThirdArgument) -> BTreeSet<usize> {
    image
        .lea_references(&locations_naming(image, source))
        .into_iter()
        .filter_map(|site| entry_before(image, site))
        .filter(|&start| takes_arguments(&decode_at(image, start, ENTRY_DECODE), third))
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

fn points_at(instruction: &Instruction, slot: i64) -> bool {
    let lea = instruction.mnemonic() == Mnemonic::Lea
        && instruction.op0_register() == Register::RDI
        && stack_slot(instruction) == Some(slot);
    let at_top = slot == 0
        && instruction.mnemonic() == Mnemonic::Mov
        && instruction.op0_register() == Register::RDI
        && instruction.op1_kind() == OpKind::Register
        && instruction.op1_register() == Register::RSP;

    lea || at_top
}

fn callee(image: &MainImage, call: &Instruction) -> Option<usize> {
    if call.mnemonic() != Mnemonic::Call {
        return None;
    }

    if call.op0_kind() == OpKind::NearBranch64 {
        return Some(call.near_branch64() as usize);
    }

    call.is_ip_rel_memory_operand()
        .then(|| read_word(image, call.ip_rel_memory_address() as usize))
        .flatten()
        .filter(|&target| image.is_code(target))
}

fn decrements_count(instructions: &[Instruction], slot: i64) -> Option<bool> {
    let [load, decrement, skip] = instructions else {
        return None;
    };

    let counter = load.op0_register();
    let loads = load.mnemonic() == Mnemonic::Mov
        && load.op1_kind() == OpKind::Memory
        && stack_slot(load) == Some(slot);
    let decrements = decrement.mnemonic() == Mnemonic::Dec
        && decrement.op0_kind() == OpKind::Memory
        && decrement.memory_base() == counter
        && decrement.memory_displacement64() == 0;

    (loads && decrements && skip.mnemonic() == Mnemonic::Jne).then(|| decrement.has_lock_prefix())
}

pub fn drop_of_third_argument(
    instructions: &[Instruction],
    callee: impl Fn(&Instruction) -> Option<usize>,
) -> Option<StateDrop> {
    let slot = instructions.iter().find_map(|instruction| {
        (instruction.mnemonic() == Mnemonic::Mov
            && instruction.op0_kind() == OpKind::Memory
            && instruction.op1_register() == Register::RDX)
            .then(|| stack_slot(instruction))
            .flatten()
    })?;

    instructions.windows(5).find_map(|run| {
        let [.., address, call] = run else {
            return None;
        };

        if !points_at(address, slot) {
            return None;
        }

        let target = callee(call)?;

        match decrements_count(&run[..3], slot) {
            Some(atomic) => Some(StateDrop::CountThenSlow {
                slow: target,
                atomic,
            }),
            None => (call.op0_kind() == OpKind::NearBranch64).then_some(StateDrop::Whole(target)),
        }
    })
}

pub fn resolve(image: &MainImage) -> Option<PinKit> {
    let dialog = only(function_starts(image, DIALOG_SOURCE, ThirdArgument::Word)).part("dialog")?;
    let shared = only(function_starts(image, SHARED_SOURCE, ThirdArgument::Flag)).part("shared")?;

    let drop_state = drop_of_third_argument(&decode_at(image, dialog, BODY_DECODE), |call| {
        callee(image, call)
    })
    .part("drop state")?;

    Some(PinKit {
        dialog,
        shared,
        drop_state,
    })
}

fn drop_state(drop: StateDrop, mut state: usize) {
    match drop {
        StateDrop::Whole(whole) => {
            let whole: DropFn = unsafe { std::mem::transmute::<usize, DropFn>(whole) };

            whole(&mut state);
        }

        StateDrop::CountThenSlow { slow, atomic } => {
            let count = state as *mut usize;

            let last = if atomic {
                let count = unsafe { AtomicUsize::from_ptr(count) };

                let last = count.fetch_sub(1, Ordering::Release) == 1;

                if last {
                    fence(Ordering::Acquire);
                }

                last
            } else {
                unsafe {
                    count.write(count.read() - 1);

                    count.read() == 0
                }
            };

            if last {
                let slow: DropFn = unsafe { std::mem::transmute::<usize, DropFn>(slow) };

                slow(&mut state);
            }
        }
    }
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
        let pin: SharedFn = unsafe { std::mem::transmute::<usize, SharedFn>(kit.shared) };

        drop_state(kit.drop_state, state);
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
    use crate::hooks::asm::decode;

    const AT: usize = 0x1000;

    fn direct(call: &Instruction) -> Option<usize> {
        (call.mnemonic() == Mnemonic::Call && call.op0_kind() == OpKind::NearBranch64)
            .then(|| call.near_branch64() as usize)
    }

    #[test]
    fn finds_the_drop_of_the_spilled_third_argument() {
        let code = [
            0x48, 0x89, 0x54, 0x24, 0x08, 0x48, 0x8d, 0x7c, 0x24, 0x10, 0xe8, 0x00, 0x00, 0x00,
            0x00, 0x48, 0x8d, 0x7c, 0x24, 0x08, 0xe8, 0x10, 0x00, 0x00, 0x00,
        ];

        let found = drop_of_third_argument(&decode(&code, AT), direct);

        assert_eq!(found, Some(StateDrop::Whole(AT + code.len() + 0x10)));
    }

    #[test]
    fn finds_an_inlined_count_decrement_and_its_slow_drop() {
        let code = [
            0x48, 0x89, 0x14, 0x24, 0x48, 0x8b, 0x04, 0x24, 0x48, 0xff, 0x08, 0x75, 0x08, 0x48,
            0x89, 0xe7, 0xe8, 0x10, 0x00, 0x00, 0x00,
        ];

        let found = drop_of_third_argument(&decode(&code, AT), direct);

        assert_eq!(
            found,
            Some(StateDrop::CountThenSlow {
                slow: AT + code.len() + 0x10,
                atomic: false,
            })
        );
    }

    #[test]
    fn needs_the_spill_to_find_a_drop() {
        let code = [0x48, 0x8d, 0x7c, 0x24, 0x08, 0xe8, 0x10, 0x00, 0x00, 0x00];

        assert_eq!(drop_of_third_argument(&decode(&code, AT), direct), None);
    }

    #[test]
    fn the_dialog_keeps_a_word_and_the_pin_a_flag() {
        let dialog = [
            0x4d, 0x89, 0xc7, 0x49, 0x89, 0xce, 0x49, 0x89, 0xd5, 0x48, 0x89, 0xf3, 0x49, 0x89,
            0xfc, 0xe8, 0x00, 0x00, 0x00, 0x00,
        ];
        let pin = [
            0x4d, 0x89, 0xc7, 0x49, 0x89, 0xce, 0x89, 0xd5, 0x48, 0x89, 0xf3, 0x49, 0x89, 0xfc,
            0xe8, 0x00, 0x00, 0x00, 0x00,
        ];

        assert!(takes_arguments(&decode(&dialog, AT), ThirdArgument::Word));
        assert!(!takes_arguments(&decode(&dialog, AT), ThirdArgument::Flag));
        assert!(takes_arguments(&decode(&pin, AT), ThirdArgument::Flag));
        assert!(!takes_arguments(&decode(&pin, AT), ThirdArgument::Word));
    }
}
