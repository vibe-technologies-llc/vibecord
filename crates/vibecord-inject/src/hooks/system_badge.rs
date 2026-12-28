use std::{
    ffi::c_void,
    panic::catch_unwind,
    sync::atomic::{AtomicUsize, Ordering},
};

use iced_x86::{Instruction, Mnemonic, OpKind, Register};
use vibecord_control::known::no_system_badge;

use super::{
    asm::{decode, decode_at, decode_up_to, is_slot_call, read_word},
    kits::Kits,
    plugin_switches,
};
use crate::{
    hook::{HookError, InlineHook},
    image::{Located, MainImage},
    registry::{Found, Hook},
};

const COUNT_VISIBLE: &[u8] = b"count-visible";
const CALL_SEARCH: usize = 0x800;
const SUM_DECODE: usize = 0x100;
const KIND_COPY_REACH: usize = 4;
const DOT_TEST_REACH: usize = 24;
const COUNT_KIND: u64 = 2;
const DOT_KIND: u64 = 1;

static SUM_ORIGINAL: AtomicUsize = AtomicUsize::new(0);

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Badge {
    kind: u64,
    count: u64,
}

const NO_BADGE: Badge = Badge { kind: 0, count: 0 };

type SumFn = extern "C" fn(*mut c_void) -> Badge;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BadgeSum {
    pub call: usize,
    pub sum: usize,
}

fn register_move(instruction: &Instruction) -> Option<(Register, Register)> {
    (instruction.mnemonic() == Mnemonic::Mov
        && instruction.op0_kind() == OpKind::Register
        && instruction.op1_kind() == OpKind::Register)
        .then(|| (instruction.op0_register(), instruction.op1_register()))
}

fn compares_with(instruction: &Instruction, register: Register, value: u64) -> bool {
    instruction.mnemonic() == Mnemonic::Cmp
        && instruction.op0_kind() == OpKind::Register
        && instruction.op0_register() == register
        && matches!(
            instruction.op1_kind(),
            OpKind::Immediate8 | OpKind::Immediate8to32 | OpKind::Immediate32
        )
        && instruction.immediate(1) == value
}

pub fn returns_a_badge(body: &[Instruction]) -> bool {
    let body: Vec<&Instruction> = body
        .iter()
        .take_while(|instruction| instruction.mnemonic() != Mnemonic::Ret)
        .collect();

    let picks_the_kind = body.windows(2).any(|pair| {
        pair[0].mnemonic() == Mnemonic::Mov
            && pair[0].op0_register() == Register::EAX
            && pair[0].op1_kind() == OpKind::Immediate32
            && u64::from(pair[0].immediate32()) == COUNT_KIND
            && pair[1].mnemonic() == Mnemonic::Cmove
            && pair[1].op0_register() == Register::EAX
    });
    let returns_the_count = body
        .iter()
        .rev()
        .find_map(|instruction| register_move(instruction).filter(|(to, _)| *to == Register::EDX))
        .is_some();

    picks_the_kind && returns_the_count
}

pub fn tests_for_a_dot(after: &[Instruction]) -> bool {
    let Some(kind) = after
        .iter()
        .take(KIND_COPY_REACH)
        .find_map(|instruction| {
            register_move(instruction).filter(|(_, from)| *from == Register::EAX)
        })
        .map(|(to, _)| to)
    else {
        return false;
    };

    after
        .iter()
        .take(DOT_TEST_REACH)
        .any(|instruction| compares_with(instruction, kind, DOT_KIND))
}

fn sum_calls(image: &MainImage, site: usize) -> Vec<BadgeSum> {
    let Some(before) = decode_up_to(image, site, CALL_SEARCH) else {
        return Vec::new();
    };

    before
        .iter()
        .filter(|call| is_slot_call(call))
        .filter_map(|call| {
            let sum = read_word(image, call.ip_rel_memory_address() as usize)
                .filter(|&sum| image.is_code(sum))?;
            let next = call.next_ip() as usize;
            let after = image.code(next, CALL_SEARCH.min(site - next))?;

            (tests_for_a_dot(&decode(after, next))
                && returns_a_badge(&decode_at(image, sum, SUM_DECODE)))
            .then_some(BadgeSum {
                call: call.ip() as usize,
                sum,
            })
        })
        .collect()
}

pub fn badge_sum(image: &MainImage) -> Option<BadgeSum> {
    let mut found: Vec<BadgeSum> = image
        .lea_references(&image.find_data(COUNT_VISIBLE))
        .into_iter()
        .flat_map(|site| sum_calls(image, site))
        .collect();

    found.sort_unstable_by_key(|found| found.call);
    found.dedup();

    let [only] = found[..] else {
        return None;
    };

    Some(only)
}

fn hides_the_badge() -> bool {
    catch_unwind(|| plugin_switches::is_on(no_system_badge::ID)).unwrap_or(false)
}

extern "C" fn sum_detour(units: *mut c_void) -> Badge {
    let original: SumFn =
        unsafe { std::mem::transmute::<usize, SumFn>(SUM_ORIGINAL.load(Ordering::Acquire)) };

    let badge = original(units);

    if hides_the_badge() { NO_BADGE } else { badge }
}

pub struct SystemBadge;

impl Hook for SystemBadge {
    fn id(&self) -> &'static str {
        "system-badge"
    }

    fn summary(&self) -> &'static str {
        "keeps the unread badge off the taskbar icon (No System Badge)"
    }

    fn locate(&self, image: &MainImage, _kits: &Kits, found: &mut Found) -> Located {
        match badge_sum(image) {
            Some(badge) => {
                found.keep(badge.sum);

                Located::At(badge.call)
            }

            None => Located::NotFound,
        }
    }

    unsafe fn install(
        &self,
        target: *mut u8,
        _kits: &Kits,
        found: &Found,
    ) -> Result<InlineHook, HookError> {
        let Some(&sum) = found.get::<usize>() else {
            return Err(HookError::Unresolved { ip: target as u64 });
        };

        SUM_ORIGINAL.store(sum, Ordering::Release);

        let installed = unsafe { InlineHook::redirect_call(target, sum_detour as *const u8) }?;

        plugin_switches::refresh_in_background();

        Ok(installed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const AT: usize = 0x1000;

    const SUM_TAIL: [u8; 18] = [
        0x85, 0xdb, 0xb8, 0x02, 0x00, 0x00, 0x00, 0x0f, 0x44, 0xc5, 0x89, 0xda, 0x48, 0x83, 0xc4,
        0x18, 0x5b, 0xc3,
    ];
    const CALLER_AFTER: [u8; 22] = [
        0x89, 0x54, 0x24, 0x0c, 0x89, 0xc5, 0x48, 0x8d, 0x7c, 0x24, 0x90, 0x45, 0x31, 0xed, 0x84,
        0xdb, 0x44, 0x0f, 0x45, 0xed, 0x83, 0xfd,
    ];

    fn caller_after(dot: u8) -> Vec<u8> {
        let mut code = CALLER_AFTER.to_vec();

        code.push(dot);

        code
    }

    #[test]
    fn the_sum_answers_a_count_kind_and_its_count() {
        let mut other = SUM_TAIL;

        other[3] = 0x03;

        assert!(returns_a_badge(&decode(&SUM_TAIL, AT)));
        assert!(!returns_a_badge(&decode(&other, AT)));
    }

    #[test]
    fn the_caller_tests_the_kind_for_a_dot() {
        assert!(tests_for_a_dot(&decode(&caller_after(0x01), AT)));
        assert!(!tests_for_a_dot(&decode(&caller_after(0x02), AT)));
    }
}
