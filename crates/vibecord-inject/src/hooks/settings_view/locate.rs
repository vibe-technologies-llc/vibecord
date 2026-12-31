use std::collections::HashMap;

use iced_x86::{Decoder, DecoderOptions, Instruction, Mnemonic, OpKind, Register};

#[cfg(unix)]
use super::super::asm::slot_call;
use super::super::{
    asm::{self, behind_thunk, read_word},
    flex_style::{self, CellSetters},
    text_field::{self, TextFieldKit},
};
#[cfg(unix)]
use super::shaped;
use crate::{image::MainImage, parts::Part};

const SWITCH_TYPE_NAME: &[u8] = b"leyline::hosted::Switch";
const SWITCH_SEEDS: [&[u8]; 4] = [
    b"a11y-sync-forced-colors",
    b"dp-persistent-codes",
    b"forum-post-everyone",
    b"access-rules-gate",
];
const HEADING_ANCHOR: &[u8] = b"DESKTOP_PHOENIX_FOLDERS";
const SEARCH_ANCHOR: &[u8] = b"user-settings-search";
const SEARCH_CALLER_BYTES: usize = 0x200;
const SEARCH_CALLEE_BYTES: usize = 0x400;
const SEARCH_OFFSET_WITHIN: usize = 16;
const CLICK_DECODE_LIMIT: usize = 48;
const MAX_VTABLE_ALIGN: usize = 16;
const COLUMN_STYLES: usize = 2;
const PAGE_CALLS: usize = 3;
#[cfg(unix)]
const PAGE_BEFORE_BYTES: usize = 0x80;
#[cfg(windows)]
const PAGE_BEFORE_BYTES: usize = 0x100;
const PAGE_AFTER_BYTES: usize = 0x400;
const RESYNC_OFFSETS: usize = 16;
#[cfg(unix)]
const OUT_ARGUMENT_REACH: usize = 2;
const CHILD_DECODE_BYTES: usize = 0x80;
const ELEMENT_COPY_DECODE_BYTES: usize = 0x20;
const ELEMENT_COPY_MOVES: usize = 4;
const ELEMENT_BYTES: usize = 0x20;
const TAIL_DECODE_BYTES: usize = 0x400;
const NAME_STORE_REACH: usize = 4;
const FUNCTION_REACH: usize = 0x200;
const SEED_REACH: usize = 6;
const SITE_DECODE_BYTES: usize = 0x500;
const SITE_CALLS: usize = 24;
const HASH_REACH: usize = 8;
const MIN_VOTES: usize = 2;

// The same fluent GPUI builders are used on both platforms, but the
// destination and argument registers are different.  Keeping these as ABI
// roles makes the structural locator independent of the current executable's
// layout.
#[cfg(unix)]
const OUT_REGISTER: Register = Register::RDI;
#[cfg(windows)]
const OUT_REGISTER: Register = Register::RCX;
#[cfg(unix)]
const INPUT_REGISTER: Register = Register::RSI;
#[cfg(windows)]
const INPUT_REGISTER: Register = Register::RDX;
#[cfg(unix)]
const HASH_REGISTER: Register = Register::RCX;
#[cfg(windows)]
const HASH_REGISTER: Register = Register::R9;
#[cfg(unix)]
const THIRD_WORD_REGISTER: Register = Register::EDX;
#[cfg(windows)]
const THIRD_WORD_REGISTER: Register = Register::R8D;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    Call { target: Option<usize> },
    Lea { address: usize },
    LoadRdi,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PagePicks {
    pub div: usize,
    pub location: usize,
    pub column: [usize; COLUMN_STYLES],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ArmPicks {
    pub div: usize,
    pub location: usize,
    pub column: [usize; COLUMN_STYLES],
    pub switch: usize,
    pub label: usize,
    pub rich_translate: usize,
    pub description: usize,
    pub row_element: usize,
    pub child: usize,
    pub field_size: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HeadingMake {
    Text(usize),
    Variant { function: usize, variant: u32 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Heading {
    pub make: HeadingMake,
    pub append: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SearchQuery {
    pub offset: usize,
    pub as_str: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SearchFilter {
    pub function: usize,
    pub query: SearchQuery,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ViewKit {
    pub picks: ArmPicks,
    pub translate: usize,
    pub into_any: usize,
    pub click_slot: usize,
    pub heading: Option<Heading>,
    pub search: Option<SearchFilter>,
    pub flex: Option<CellSetters>,
    pub into_element: Option<usize>,
    pub text_field: Option<TextFieldKit>,
}

fn calls(steps: &[Step]) -> impl Iterator<Item = Option<usize>> + '_ {
    steps.iter().filter_map(|step| match step {
        Step::Call { target } => Some(*target),
        _ => None,
    })
}

fn stack_lea_out(instruction: &Instruction) -> Option<u64> {
    (instruction.mnemonic() == Mnemonic::Lea
        && instruction.op0_register() == OUT_REGISTER
        && instruction.memory_base() == Register::RSP
        && instruction.memory_index() == Register::None)
        .then(|| instruction.memory_displacement64())
}

fn stores_to_stack(instruction: &Instruction, displacement: u64) -> bool {
    instruction.op_count() > 0
        && instruction.op0_kind() == OpKind::Memory
        && instruction.memory_base() == Register::RSP
        && instruction.memory_index() == Register::None
        && instruction.memory_displacement64() == displacement
}

fn is_immediate(kind: OpKind) -> bool {
    matches!(
        kind,
        OpKind::Immediate8to64 | OpKind::Immediate32to64 | OpKind::Immediate32
    )
}

pub fn search_query_in(
    instructions: &[Instruction],
    slot_target: impl Fn(&Instruction) -> Option<usize>,
) -> Option<SearchQuery> {
    let add = instructions
        .iter()
        .take(SEARCH_OFFSET_WITHIN)
        .position(|instruction| {
            instruction.mnemonic() == Mnemonic::Add
                && instruction.op0_kind() == OpKind::Register
                && instruction.op0_register() == INPUT_REGISTER
                && is_immediate(instruction.op1_kind())
        })?;
    let offset = usize::try_from(instructions[add].immediate(1)).ok()?;
    let after = &instructions[add + 1..];

    let as_str = after.windows(2).enumerate().find_map(|(at, pair)| {
        let copy = stack_lea_out(&pair[0])?;
        let calls_slot = pair[1].mnemonic() == Mnemonic::Call && pair[1].is_ip_rel_memory_operand();
        let filled = after[..at]
            .iter()
            .any(|earlier| stack_lea_out(earlier) == Some(copy) || stores_to_stack(earlier, copy));

        (calls_slot && filled)
            .then(|| slot_target(&pair[1]))
            .flatten()
    })?;

    Some(SearchQuery { offset, as_str })
}

fn resolve_search(image: &MainImage) -> Option<SearchFilter> {
    let anchors = image.find_data(SEARCH_ANCHOR);

    let mut found: Vec<SearchFilter> = image
        .lea_references(&anchors)
        .into_iter()
        .filter_map(|site| search_query_after(image, site))
        .collect();

    found.dedup();

    match found[..] {
        [query] => Some(query),
        _ => None,
    }
}

fn search_query_after(image: &MainImage, site: usize) -> Option<SearchFilter> {
    decode(image, site, SEARCH_CALLER_BYTES)
        .iter()
        .take_while(|instruction| instruction.mnemonic() != Mnemonic::Ret)
        .filter(|instruction| {
            instruction.mnemonic() == Mnemonic::Call
                && instruction.op0_kind() == OpKind::NearBranch64
        })
        .find_map(|call| {
            let function = call.near_branch64() as usize;
            let callee = decode(image, function, SEARCH_CALLEE_BYTES);

            let query = search_query_in(&callee, |slot_call| {
                read_word(image, slot_call.ip_rel_memory_address() as usize)
                    .filter(|target| image.is_code(*target))
            })?;

            Some(SearchFilter { function, query })
        })
}

pub(super) fn decode(image: &MainImage, at: usize, bytes: usize) -> Vec<Instruction> {
    let Some(code) = image.code(at, bytes).or_else(|| image.code(at, 15)) else {
        return Vec::new();
    };

    Decoder::with_ip(64, code, at as u64, DecoderOptions::NONE)
        .into_iter()
        .take_while(|instruction| !instruction.is_invalid())
        .collect()
}

fn step_of(image: &MainImage, instruction: &Instruction) -> Option<Step> {
    match instruction.mnemonic() {
        Mnemonic::Call => {
            let target = if instruction.is_ip_rel_memory_operand() {
                read_word(image, instruction.ip_rel_memory_address() as usize)
            } else if instruction.op0_kind() == OpKind::NearBranch64 {
                Some(instruction.near_branch64() as usize)
            } else {
                None
            };

            Some(Step::Call {
                target: target.filter(|target| image.is_code(*target)),
            })
        }

        Mnemonic::Lea if instruction.is_ip_rel_memory_operand() => Some(Step::Lea {
            address: instruction.ip_rel_memory_address() as usize,
        }),

        Mnemonic::Mov
            if instruction.op0_register() == OUT_REGISTER
                && instruction.op1_kind() == OpKind::Memory
                && !instruction.is_ip_rel_memory_operand() =>
        {
            Some(Step::LoadRdi)
        }

        _ => None,
    }
}

pub fn click_slot_in(
    instructions: &[Instruction],
    is_vtable: impl Fn(usize) -> bool,
) -> Option<usize> {
    instructions.iter().enumerate().find_map(|(index, lea)| {
        if lea.mnemonic() != Mnemonic::Lea || !lea.is_ip_rel_memory_operand() {
            return None;
        }

        let vtable = lea.ip_rel_memory_address() as usize;
        let register = lea.op0_register();

        if !is_vtable(vtable) {
            return None;
        }

        instructions[index + 1..].iter().find_map(|store| {
            let stores_vtable = store.mnemonic() == Mnemonic::Mov
                && store.op0_kind() == OpKind::Memory
                && store.op1_kind() == OpKind::Register
                && store.op1_register() == register
                && store.memory_base() != Register::RSP
                && store.memory_base() != Register::RIP;

            stores_vtable
                .then(|| (store.memory_displacement64() as usize).checked_sub(8))
                .flatten()
        })
    })
}

fn looks_like_vtable(image: &MainImage, address: usize) -> bool {
    let Some(size) = read_word(image, address + 8) else {
        return false;
    };
    let Some(align) = read_word(image, address + 16) else {
        return false;
    };

    align.is_power_of_two() && align <= MAX_VTABLE_ALIGN && size % align == 0
}

pub fn pick_page(before: &[Step]) -> Option<PagePicks> {
    let calls: Vec<(usize, Option<usize>)> = before
        .iter()
        .enumerate()
        .filter_map(|(index, step)| match step {
            Step::Call { target } => Some((index, *target)),
            _ => None,
        })
        .collect();

    let [(div_at, div), (_, first), (_, second)] = calls[calls.len().checked_sub(PAGE_CALLS)?..]
    else {
        return None;
    };
    let location = before[..div_at].iter().rev().find_map(|step| match step {
        Step::Lea { address } => Some(*address),
        _ => None,
    })?;

    Some(PagePicks {
        div: div?,
        location,
        column: [first?, second?],
    })
}

pub fn pick_heading(steps: &[Step], translate: usize) -> Option<Heading> {
    let mut after = calls(steps)
        .skip_while(|target| *target != Some(translate))
        .skip(1);

    Some(Heading {
        make: HeadingMake::Text(after.next()??),
        append: after.next()??,
    })
}

pub fn vote<T: Copy + Eq + std::hash::Hash>(
    ballots: impl IntoIterator<Item = T>,
    least: usize,
) -> Option<T> {
    let mut counts: HashMap<T, usize> = HashMap::new();

    for ballot in ballots {
        *counts.entry(ballot).or_default() += 1;
    }

    let most = counts.values().copied().max()?;
    let mut winners = counts.iter().filter(|(_, count)| **count == most);

    let (winner, _) = winners.next()?;

    (most >= least && winners.next().is_none()).then_some(*winner)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SiteCall {
    pub target: usize,
    pub hashed: bool,
    #[cfg(windows)]
    field_size: Option<usize>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct SiteRoles {
    label: Option<usize>,
    rich_translate: Option<usize>,
    description: Option<usize>,
}

fn site_roles(calls: &[SiteCall], switch: usize, translate: usize) -> SiteRoles {
    let plain = |call: &&SiteCall| call.target != switch && call.target != translate;
    let Some(label_at) = calls.iter().position(|call| plain(&call) && !call.hashed) else {
        return SiteRoles::default();
    };
    let rich_at = calls[label_at + 1..]
        .iter()
        .position(|call| plain(&call) && call.hashed)
        .map(|offset| label_at + 1 + offset);

    SiteRoles {
        label: Some(calls[label_at].target),
        rich_translate: rich_at.map(|at| calls[at].target),
        description: rich_at
            .and_then(|at| calls.get(at + 1))
            .filter(plain)
            .map(|call| call.target),
    }
}

#[cfg(windows)]
fn win64_site_roles(
    image: &MainImage,
    calls: &[SiteCall],
    switch: usize,
    translate: usize,
) -> SiteRoles {
    // MSVC emits plain copies between fluent Switch calls. Real field setters
    // retain the stable copy-back tail that we need to invoke later.
    let calls: Vec<SiteCall> = calls
        .iter()
        .copied()
        .filter(|call| call.hashed || tail_copy(image, call.target).is_some())
        .collect();
    site_roles(&calls, switch, translate)
}

pub fn label_setter(calls: &[SiteCall], switch: usize, translate: usize) -> Option<usize> {
    calls
        .iter()
        .find(|call| !call.hashed && call.target != switch && call.target != translate)
        .map(|call| call.target)
}

pub fn rich_call(calls: &[SiteCall], switch: usize, translate: usize) -> Option<(usize, usize)> {
    let plain = |call: &SiteCall| call.target != switch && call.target != translate;

    let label_at = calls.iter().position(|call| plain(call) && !call.hashed)?;
    let rich_at = label_at
        + 1
        + calls[label_at + 1..]
            .iter()
            .position(|call| plain(call) && call.hashed)?;

    Some((rich_at, calls[rich_at].target))
}

pub fn described_by(
    calls: &[SiteCall],
    switch: usize,
    translate: usize,
    setter_of: impl FnOnce(usize) -> Option<usize>,
) -> Option<(usize, usize)> {
    let (rich_at, rich) = rich_call(calls, switch, translate)?;
    let next = calls
        .get(rich_at + 1)
        .filter(|call| call.target != switch && call.target != translate)?;

    Some((rich, setter_of(next.target)?))
}

pub(super) fn call_target(image: &MainImage, instruction: &Instruction) -> Option<usize> {
    if instruction.mnemonic() != Mnemonic::Call {
        return None;
    }

    let target = if instruction.is_ip_rel_memory_operand() {
        read_word(image, instruction.ip_rel_memory_address() as usize)?
    } else if instruction.op0_kind() == OpKind::NearBranch64 {
        instruction.near_branch64() as usize
    } else {
        return None;
    };

    image.is_code(target).then(|| behind_thunk(image, target))
}

pub(super) fn writes(instruction: &Instruction, register: Register) -> bool {
    instruction.op_count() > 0
        && instruction.op0_kind() == OpKind::Register
        && instruction.op0_register() == register
}

fn loads_hash(instruction: &Instruction) -> bool {
    writes(instruction, HASH_REGISTER) && instruction.op1_kind() == OpKind::Immediate64
}

#[cfg(unix)]
fn loads_rdi_from_memory(instruction: &Instruction) -> bool {
    instruction.mnemonic() == Mnemonic::Mov
        && writes(instruction, Register::RDI)
        && instruction.op1_kind() == OpKind::Memory
        && !instruction.is_ip_rel_memory_operand()
}

#[cfg(unix)]
pub fn element_calls(
    instructions: &[Instruction],
    target: impl Fn(&Instruction) -> Option<usize>,
) -> Vec<usize> {
    instructions
        .iter()
        .enumerate()
        .filter_map(|(index, call)| {
            let before = &instructions[index.saturating_sub(OUT_ARGUMENT_REACH)..index];

            let converts = before.iter().any(loads_rdi_from_memory)
                && before.iter().any(|setup| writes(setup, INPUT_REGISTER));

            converts.then(|| target(call)).flatten()
        })
        .collect()
}

#[cfg(unix)]
pub fn is_element_copy(instructions: &[Instruction]) -> bool {
    let [first, copies @ .., last] = instructions else {
        return false;
    };

    let moves_out = first.mnemonic() == Mnemonic::Mov
        && writes(first, Register::RAX)
        && first.op1_kind() == OpKind::Register
        && first.op1_register() == OUT_REGISTER;
    let copies_words = copies.len() == ELEMENT_COPY_MOVES
        && copies.iter().all(|copy| {
            let through = if copy.op0_kind() == OpKind::Memory {
                OUT_REGISTER
            } else {
                INPUT_REGISTER
            };

            matches!(copy.mnemonic(), Mnemonic::Movups | Mnemonic::Movaps)
                && copy.memory_base() == through
                && copy.memory_displacement64() < ELEMENT_BYTES as u64
        });

    moves_out && copies_words && last.mnemonic() == Mnemonic::Ret
}

pub(super) fn decode_function(image: &MainImage, at: usize, bytes: usize) -> Vec<Instruction> {
    decode(image, at, bytes)
        .into_iter()
        .take_while(|instruction| instruction.mnemonic() != Mnemonic::Ret)
        .collect()
}

#[cfg(unix)]
pub(super) fn takes_any_element(image: &MainImage, child: usize) -> bool {
    let first_slot = decode_function(image, child, CHILD_DECODE_BYTES)
        .iter()
        .find_map(slot_call)
        .and_then(|slot| read_word(image, slot))
        .filter(|target| image.is_code(*target));

    first_slot.is_some_and(|conversion| {
        let code = decode(image, conversion, ELEMENT_COPY_DECODE_BYTES);
        let end = code
            .iter()
            .position(|instruction| instruction.mnemonic() == Mnemonic::Ret);

        end.is_some_and(|end| is_element_copy(&code[..=end]))
    })
}

fn tail_copy(image: &MainImage, function: usize) -> Option<usize> {
    decode_function(image, function, TAIL_DECODE_BYTES)
        .iter()
        .rev()
        .find(|instruction| {
            writes(instruction, THIRD_WORD_REGISTER)
                && instruction.op1_kind() == OpKind::Immediate32
        })
        .map(|copy| copy.immediate32() as usize)
}

fn is_plain_field_setter(image: &MainImage, setter: usize, field_size: usize) -> bool {
    let code = decode_function(image, setter, TAIL_DECODE_BYTES);

    tail_copy(image, setter) == Some(field_size)
        && !attaches_a_handler(&code, |address| looks_like_vtable(image, address))
}

pub fn attaches_a_handler(code: &[Instruction], is_vtable: impl Fn(usize) -> bool) -> bool {
    code.iter().any(|instruction| {
        instruction.mnemonic() == Mnemonic::Lea
            && instruction.is_ip_rel_memory_operand()
            && is_vtable(instruction.ip_rel_memory_address() as usize)
    })
}

pub(super) fn decode_before(image: &MainImage, site: usize, bytes: usize) -> Vec<Instruction> {
    let Some((from, window)) = image.code_before(site, bytes) else {
        return Vec::new();
    };

    (0..RESYNC_OFFSETS.min(window.len()))
        .find_map(|skip| {
            let decoded = asm::decode(&window[skip..], from + skip);
            let synced = decoded
                .iter()
                .any(|instruction| instruction.next_ip() as usize == site);

            synced.then(|| {
                decoded
                    .into_iter()
                    .take_while(|instruction| (instruction.ip() as usize) < site)
                    .collect()
            })
        })
        .unwrap_or_default()
}

struct PageAnchor {
    picks: PagePicks,
    heading: Option<Heading>,
    into_any: usize,
    child: usize,
}

#[cfg(windows)]
#[derive(Clone, Copy)]
struct PageCall {
    target: usize,
    three_arguments: bool,
}

#[cfg(windows)]
fn pick_win64_builders(calls: &[PageCall], picks: PagePicks) -> Option<(usize, usize)> {
    // The settings view builds a second column immediately after its heading.
    // Match that relationship, rather than a code address, to find the
    // Element conversion and child builder in a new Discord build.
    let columns = calls
        .windows(2)
        .position(|pair| pair[0].target == picks.column[0] && pair[1].target == picks.column[1])?
        + 1;

    let conversion = (columns + 1..calls.len()).find(|&at| {
        let target = calls[at].target;
        target != picks.div
            && target != picks.column[0]
            && target != picks.column[1]
            && calls[..columns].iter().any(|call| call.target == target)
    })?;
    let child = calls[conversion + 1..]
        .iter()
        .take_while(|call| call.target != picks.div)
        .find(|call| call.three_arguments)?;

    Some((calls[conversion].target, child.target))
}

#[cfg(windows)]
fn is_win64_element_copy(instructions: &[Instruction]) -> bool {
    let instructions: Vec<&Instruction> = instructions
        .iter()
        .skip_while(|instruction| instruction.mnemonic() == Mnemonic::Int3)
        .take_while(|instruction| instruction.mnemonic() != Mnemonic::Ret)
        .collect();
    let [first, copies @ ..] = instructions.as_slice() else {
        return false;
    };

    let moves_out = first.mnemonic() == Mnemonic::Mov
        && writes(first, Register::RAX)
        && first.op1_kind() == OpKind::Register
        && first.op1_register() == OUT_REGISTER;
    let copies_words = copies.len() == ELEMENT_COPY_MOVES
        && copies.iter().all(|copy| {
            let through = if copy.op0_kind() == OpKind::Memory {
                OUT_REGISTER
            } else {
                INPUT_REGISTER
            };

            matches!(copy.mnemonic(), Mnemonic::Movups | Mnemonic::Movaps)
                && copy.memory_base() == through
                && copy.memory_displacement64() < ELEMENT_BYTES as u64
        });

    moves_out && copies_words
}

#[cfg(windows)]
fn takes_win64_any_element(image: &MainImage, target: usize) -> bool {
    decode_function(image, target, CHILD_DECODE_BYTES)
        .iter()
        .filter_map(|instruction| call_target(image, instruction))
        .any(|conversion| {
            let conversion = decode(image, conversion, ELEMENT_COPY_DECODE_BYTES);
            is_win64_element_copy(&conversion)
        })
}

#[cfg(windows)]
fn win64_page_builders(
    image: &MainImage,
    instructions: &[Instruction],
    picks: PagePicks,
) -> Option<(usize, usize)> {
    let calls: Vec<PageCall> = instructions
        .iter()
        .enumerate()
        .filter_map(|(index, instruction)| {
            let target = call_target(image, instruction)?;
            let setup: Vec<&Instruction> = instructions[..index]
                .iter()
                .rev()
                .take_while(|instruction| instruction.mnemonic() != Mnemonic::Call)
                .collect();
            let argument_mask = [Register::RCX, Register::RDX, Register::R8, Register::R9]
                .into_iter()
                .enumerate()
                .fold(0, |mask, (bit, register)| {
                    mask | (u8::from(
                        setup
                            .iter()
                            .any(|instruction| writes(instruction, register)),
                    ) << bit)
                });

            Some(PageCall {
                target,
                three_arguments: argument_mask & 0b111 == 0b111,
            })
        })
        .collect();

    let (into_any, _) = pick_win64_builders(&calls, picks)?;
    let mut children: Vec<usize> = calls
        .iter()
        .map(|call| call.target)
        .filter(|&target| takes_win64_any_element(image, target))
        .collect();
    children.sort_unstable();
    children.dedup();

    let [child] = children[..] else {
        return None;
    };
    Some((into_any, child))
}

#[cfg(unix)]
fn resolve_page(image: &MainImage, translate: usize) -> Option<PageAnchor> {
    anchored_page(image, translate).or_else(|| {
        shaped::resolve(image).map(|page| PageAnchor {
            picks: page.picks,
            heading: page.heading,
            into_any: page.into_any,
            child: page.child,
        })
    })
}

#[cfg(windows)]
fn resolve_page(image: &MainImage, translate: usize) -> Option<PageAnchor> {
    // The shaped fallback recognises SysV call shapes. On Win64 use the
    // anchored structural locator instead of accepting a false match.
    anchored_page(image, translate)
}

fn anchored_page(image: &MainImage, translate: usize) -> Option<PageAnchor> {
    let keys = image.find_data(HEADING_ANCHOR);
    let [site] = image.lea_references(&keys)[..] else {
        return None;
    };

    let before: Vec<Step> = decode_before(image, site, PAGE_BEFORE_BYTES)
        .iter()
        .filter_map(|instruction| step_of(image, instruction))
        .collect();
    let picks = pick_page(&before)?;

    let after = decode(image, site, PAGE_AFTER_BYTES);
    let after_steps: Vec<Step> = after
        .iter()
        .filter_map(|instruction| step_of(image, instruction))
        .collect();

    #[cfg(unix)]
    let (into_any, child) = {
        let into_any = vote_unanimous(element_calls(&after, |call| call_target(image, call)))?;
        let mut children: Vec<usize> = after
            .iter()
            .filter_map(|call| call_target(image, call))
            .filter(|&target| takes_any_element(image, target))
            .collect();

        children.sort_unstable();
        children.dedup();

        let [child] = children[..] else {
            return None;
        };
        (into_any, child)
    };
    #[cfg(windows)]
    let (into_any, child) = win64_page_builders(image, &after, picks)?;

    Some(PageAnchor {
        picks,
        heading: pick_heading(&after_steps, translate),
        into_any,
        child,
    })
}

#[cfg(unix)]
fn vote_unanimous(ballots: Vec<usize>) -> Option<usize> {
    let first = *ballots.first()?;

    ballots
        .iter()
        .all(|&ballot| ballot == first)
        .then_some(first)
}

struct SwitchElement {
    function: usize,
    size: usize,
}

fn resolve_switch_element(image: &MainImage) -> Option<SwitchElement> {
    let names = image.find_data(SWITCH_TYPE_NAME);

    let mut found: Vec<(usize, usize)> = image
        .lea_references(&names)
        .into_iter()
        .filter(|&site| names_switch_element(image, site))
        .filter_map(|site| {
            let function = asm::function_containing(image, site, FUNCTION_REACH)?;
            let size = decode_function(image, function, site - function)
                .iter()
                .find(|instruction| {
                    writes(instruction, THIRD_WORD_REGISTER)
                        && instruction.op1_kind() == OpKind::Immediate32
                })?
                .immediate32() as usize;

            Some((function, size))
        })
        .collect();

    found.dedup();

    let [(function, size)] = found[..] else {
        return None;
    };

    Some(SwitchElement { function, size })
}

fn names_switch_element(image: &MainImage, site: usize) -> bool {
    decode(image, site, NAME_STORE_REACH * 15)
        .iter()
        .take(NAME_STORE_REACH)
        .any(|store| {
            store.mnemonic() == Mnemonic::Mov
                && store.op0_kind() == OpKind::Memory
                && is_immediate(store.op1_kind())
                && store.immediate(1) == SWITCH_TYPE_NAME.len() as u64
        })
}

pub fn fills_beyond(code: &[Instruction], offset: u64) -> bool {
    let out: Vec<Register> = code
        .iter()
        .filter(|copy| {
            copy.mnemonic() == Mnemonic::Mov
                && copy.op0_kind() == OpKind::Register
                && copy.op1_kind() == OpKind::Register
                && copy.op1_register() == OUT_REGISTER
        })
        .map(Instruction::op0_register)
        .chain([OUT_REGISTER])
        .collect();

    code.iter().any(|store| {
        store.op_count() > 1
            && store.op0_kind() == OpKind::Memory
            && out.contains(&store.memory_base())
            && store.memory_index() == Register::None
            && store.memory_displacement64() >= offset
    })
}

fn seeded_switch(image: &MainImage, element_size: usize) -> Option<usize> {
    let ballots = SWITCH_SEEDS.iter().flat_map(|seed| {
        let ids = image.find_data(seed);

        image
            .lea_references(&ids)
            .into_iter()
            .filter_map(|site| switch_call_after(image, site, seed.len()))
            .filter(|&switch| {
                let code = decode_function(image, switch, TAIL_DECODE_BYTES);

                fills_beyond(&code, element_size as u64 / 2)
            })
            .collect::<Vec<_>>()
    });

    vote(ballots, 1)
}

fn switch_call_after(image: &MainImage, site: usize, len: usize) -> Option<usize> {
    let following = decode(image, site, SEED_REACH * 15);
    let lea = following.first()?;

    if !writes(lea, INPUT_REGISTER) {
        return None;
    }

    let rest = following.get(1..SEED_REACH)?;
    let call_at = rest
        .iter()
        .position(|instruction| instruction.mnemonic() == Mnemonic::Call)?;

    let sets_len = rest[..call_at].iter().any(|setup| {
        writes(setup, THIRD_WORD_REGISTER)
            && is_immediate(setup.op1_kind())
            && setup.immediate(1) == len as u64
    });

    sets_len
        .then(|| call_target(image, &rest[call_at]))
        .flatten()
}

struct SwitchPicks {
    switch: usize,
    label: usize,
    rich_translate: usize,
    description: usize,
    click_slot: usize,
    field_size: usize,
}

fn site_calls(image: &MainImage, site: usize) -> Vec<SiteCall> {
    let instructions = decode_function(image, site, SITE_DECODE_BYTES);

    instructions
        .iter()
        .enumerate()
        .filter_map(|(index, call)| {
            let target = call_target(image, call)?;
            let hashed = instructions[index.saturating_sub(HASH_REACH)..index]
                .iter()
                .rev()
                .take_while(|setup| setup.mnemonic() != Mnemonic::Call)
                .find(|setup| writes(setup, HASH_REGISTER))
                .is_some_and(loads_hash);

            Some(SiteCall {
                target,
                hashed,
                #[cfg(windows)]
                field_size: call_field_size(&instructions, index),
            })
        })
        .take(SITE_CALLS)
        .collect()
}

#[cfg(windows)]
fn call_field_size(instructions: &[Instruction], call: usize) -> Option<usize> {
    instructions[..call]
        .iter()
        .rev()
        .take_while(|instruction| instruction.mnemonic() != Mnemonic::Call)
        .find(|instruction| {
            writes(instruction, THIRD_WORD_REGISTER) && is_immediate(instruction.op1_kind())
        })
        .and_then(|instruction| usize::try_from(instruction.immediate(1)).ok())
}

fn site_click_slot(image: &MainImage, calls: &[SiteCall], label: usize) -> Option<usize> {
    let after_label = calls.iter().position(|call| call.target == label)? + 1;

    calls[after_label..].iter().find_map(|call| {
        let code = decode(image, call.target, CLICK_DECODE_LIMIT * 15);

        click_slot_in(&code, |vtable| looks_like_vtable(image, vtable))
    })
}

#[cfg(unix)]
fn field_setter_of(
    image: &MainImage,
    callee: usize,
    others: [usize; 2],
    field_size: usize,
) -> Option<usize> {
    let is_setter = |target: usize| {
        !others.contains(&target) && is_plain_field_setter(image, target, field_size)
    };

    if is_setter(callee) {
        return Some(callee);
    }

    let mut inside: Vec<usize> = decode_function(image, callee, TAIL_DECODE_BYTES)
        .iter()
        .filter_map(|call| call_target(image, call))
        .filter(|&target| is_setter(target))
        .collect();

    inside.sort_unstable();
    inside.dedup();

    match inside[..] {
        [setter] => Some(setter),
        _ => None,
    }
}

#[cfg(unix)]
fn resolve_switch(
    image: &MainImage,
    translate: usize,
    element: &SwitchElement,
) -> Option<SwitchPicks> {
    let switch = seeded_switch(image, element.size).part("switch")?;

    let slots = image.words_within(switch..switch + 1);
    let sites: Vec<Vec<SiteCall>> = image
        .call_references(&slots)
        .into_iter()
        .map(|site| site_calls(image, site))
        .collect();

    let label = vote(
        sites
            .iter()
            .filter_map(|calls| label_setter(calls, switch, translate)),
        MIN_VOTES,
    )
    .part("label")?;
    let field_size = tail_copy(image, label).part("field size")?;

    let mut setters: HashMap<usize, Option<usize>> = HashMap::new();

    let described: Vec<(usize, usize)> = sites
        .iter()
        .filter_map(|calls| {
            described_by(calls, switch, translate, |callee| {
                *setters
                    .entry(callee)
                    .or_insert_with(|| field_setter_of(image, callee, [switch, label], field_size))
            })
        })
        .collect();
    let rich_translate = vote(
        sites
            .iter()
            .filter_map(|calls| rich_call(calls, switch, translate))
            .map(|(_, rich)| rich)
            .filter(|rich| described.iter().any(|(described, _)| described == rich)),
        1,
    )
    .part("rich translate")?;

    let description = vote(
        described
            .iter()
            .filter(|(rich, _)| *rich == rich_translate)
            .map(|(_, setter)| *setter),
        1,
    )
    .part("description")?;
    let click_slot = vote(
        sites
            .iter()
            .filter_map(|calls| site_click_slot(image, calls, label)),
        MIN_VOTES,
    )
    .part("click slot")?;

    let fits = field_size <= click_slot && click_slot + 2 * size_of::<usize>() <= element.size;

    fits.then_some(SwitchPicks {
        switch,
        label,
        rich_translate,
        description,
        click_slot,
        field_size,
    })
}

#[cfg(windows)]
fn resolve_switch(
    image: &MainImage,
    translate: usize,
    element: &SwitchElement,
) -> Option<SwitchPicks> {
    let switch = seeded_switch(image, element.size).part("switch")?;
    let slots = image.words_within(switch..switch + 1);
    let mut call_sites = image.call_references(&slots);
    call_sites.extend(image.direct_call_references(switch));
    call_sites.sort_unstable();
    call_sites.dedup();

    let sites: Vec<Vec<SiteCall>> = call_sites
        .into_iter()
        .map(|site| site_calls(image, site))
        .collect();
    let roles: Vec<SiteRoles> = sites
        .iter()
        .map(|calls| win64_site_roles(image, calls, switch, translate))
        .collect();

    let label = vote(roles.iter().filter_map(|roles| roles.label), MIN_VOTES).part("label")?;
    let rich_translate = vote(
        roles.iter().filter_map(|roles| roles.rich_translate),
        MIN_VOTES,
    )
    .part("rich translate")?;
    let click_slot = vote(
        sites
            .iter()
            .filter_map(|calls| site_click_slot(image, calls, label)),
        MIN_VOTES,
    )
    .part("click slot")?;
    let field_size = tail_copy(image, label)
        .or_else(|| {
            vote(
                sites
                    .iter()
                    .flat_map(|calls| calls.iter())
                    .filter(|call| call.target == label)
                    .filter_map(|call| call.field_size)
                    .filter(|size| *size <= click_slot),
                MIN_VOTES,
            )
        })
        .part("field size")?;

    let description = vote(
        roles
            .iter()
            .zip(&sites)
            .filter(|(roles, _)| roles.rich_translate == Some(rich_translate))
            .filter_map(|(roles, calls)| {
                let setter = roles.description?;
                let plain = is_plain_field_setter(image, setter, field_size)
                    || calls
                        .iter()
                        .any(|call| call.target == setter && call.field_size == Some(field_size));
                plain.then_some(setter)
            }),
        1,
    )
    .part("description")?;

    let fits = field_size <= click_slot && click_slot + 2 * size_of::<usize>() <= element.size;
    fits.then_some(SwitchPicks {
        switch,
        label,
        rich_translate,
        description,
        click_slot,
        field_size,
    })
}

pub fn resolve(image: &MainImage, translate: usize) -> Option<ViewKit> {
    let page = resolve_page(image, translate).part("page")?;
    let element = resolve_switch_element(image).part("element")?;
    let switch = resolve_switch(image, translate, &element).part("switch")?;

    let picks = ArmPicks {
        div: page.picks.div,
        location: page.picks.location,
        column: page.picks.column,
        switch: switch.switch,
        label: switch.label,
        rich_translate: switch.rich_translate,
        description: switch.description,
        row_element: element.function,
        child: page.child,
        field_size: switch.field_size,
    };

    Some(ViewKit {
        picks,
        translate,
        into_any: page.into_any,
        click_slot: switch.click_slot,
        heading: page.heading.part("heading"),
        #[cfg(unix)]
        search: resolve_search(image).part("search"),
        // Search-field internals use a different Win64 call shape. A missing
        // search enhancer must not prevent the native page itself from
        // loading; the search box is optional in ViewKit.
        #[cfg(windows)]
        search: resolve_search(image),
        flex: flex_style::resolve(image, picks.column[1]).part("flex setters"),
        into_element: Some(page.into_any),
        text_field: text_field::resolve(image).part("text field"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOCATION: usize = 0x5000;
    const TRANSLATE: usize = 0x900;
    const SWITCH: usize = 0x200;

    fn call(target: usize) -> Step {
        Step::Call {
            target: Some(target),
        }
    }

    #[test]
    fn the_page_picks_are_the_last_three_calls_before_the_anchor() {
        let before = vec![
            Step::Lea { address: 0x4000 },
            call(0x10),
            Step::Lea { address: LOCATION },
            call(0x100),
            Step::LoadRdi,
            call(0x101),
            call(0x102),
        ];

        assert_eq!(
            pick_page(&before),
            Some(PagePicks {
                div: 0x100,
                location: LOCATION,
                column: [0x101, 0x102],
            })
        );
        assert_eq!(pick_page(&before[3..]), None);
        assert_eq!(pick_page(&[call(0x100), call(0x101)]), None);
    }

    #[test]
    fn a_vote_needs_a_unique_winner_with_enough_ballots() {
        assert_eq!(vote([1, 2, 2, 3], 2), Some(2));
        assert_eq!(vote([1, 2, 2, 3], 3), None);
        assert_eq!(vote([1, 1, 2, 2], 1), None);
        assert_eq!(vote(Vec::<usize>::new(), 1), None);
    }

    fn site_call(target: usize, hashed: bool) -> SiteCall {
        SiteCall {
            target,
            hashed,
            #[cfg(windows)]
            field_size: None,
        }
    }

    #[test]
    fn a_switch_site_names_its_label_and_what_describes_it() {
        let site = [
            site_call(SWITCH, false),
            site_call(TRANSLATE, true),
            site_call(0x202, false),
            site_call(0x203, false),
            site_call(0x204, true),
            site_call(0x205, false),
            site_call(0x206, false),
        ];
        let setter_of = |callee| (callee == 0x205).then_some(0x300);

        assert_eq!(label_setter(&site, SWITCH, TRANSLATE), Some(0x202));
        assert_eq!(label_setter(&site[..2], SWITCH, TRANSLATE), None);
        assert_eq!(
            described_by(&site, SWITCH, TRANSLATE, setter_of),
            Some((0x204, 0x300))
        );
        assert_eq!(described_by(&site[..5], SWITCH, TRANSLATE, setter_of), None);
    }

    #[cfg(unix)]
    #[test]
    fn a_switch_fills_more_of_its_out_pointer_than_a_string_does() {
        let switch = decoded(&[
            0x48, 0x89, 0xfb, 0x40, 0x88, 0xab, 0x58, 0x02, 0x00, 0x00, 0xc3,
        ]);
        let string = decoded(&[0x48, 0x89, 0xfb, 0x48, 0x89, 0x43, 0x10, 0xc3]);

        assert!(fills_beyond(&switch, 0x130));
        assert!(!fills_beyond(&string, 0x130));
    }

    #[cfg(unix)]
    #[test]
    fn an_element_copy_moves_two_words_pairs_and_returns_the_out_pointer() {
        let code = [
            0x48, 0x89, 0xf8, 0x0f, 0x10, 0x06, 0x0f, 0x10, 0x4e, 0x10, 0x0f, 0x11, 0x4f, 0x10,
            0x0f, 0x11, 0x07, 0xc3,
        ];

        assert!(is_element_copy(&decoded(&code)));
        assert!(!is_element_copy(&decoded(&code[..17])));
        assert!(!is_element_copy(&decoded(&code[3..])));
    }

    #[test]
    fn finds_the_click_handler_slot_from_the_vtable_store() {
        let code = [
            0x48, 0x8d, 0x05, 0x10, 0x00, 0x00, 0x00, 0x48, 0x89, 0x83, 0x48, 0x02, 0x00, 0x00,
        ];

        let instructions: Vec<Instruction> =
            Decoder::with_ip(64, &code, 0x1000, DecoderOptions::NONE)
                .into_iter()
                .collect();

        assert_eq!(
            click_slot_in(&instructions, |vtable| vtable == 0x1017),
            Some(0x240)
        );
        assert_eq!(click_slot_in(&instructions, |_| false), None);
    }

    #[test]
    fn a_setter_storing_a_vtable_brings_its_own_link_handler() {
        let code = decoded(&[
            0x48, 0x8d, 0x05, 0x10, 0x00, 0x00, 0x00, 0x48, 0x89, 0x43, 0x50, 0xc3,
        ]);
        let vtable = code[0].ip_rel_memory_address() as usize;

        assert!(attaches_a_handler(&code, |address| address == vtable));
        assert!(!attaches_a_handler(&code, |_| false));
        assert!(!attaches_a_handler(&code[1..], |_| true));
    }

    #[test]
    fn the_heading_functions_follow_the_translate_call() {
        let steps = vec![
            Step::Lea { address: 0x7000 },
            call(0x100),
            call(TRANSLATE),
            call(0x301),
            call(0x302),
            call(0x303),
        ];

        assert_eq!(
            pick_heading(&steps, TRANSLATE),
            Some(Heading {
                make: HeadingMake::Text(0x301),
                append: 0x302,
            })
        );
        assert_eq!(pick_heading(&steps, 0x999), None);
        assert_eq!(pick_heading(&steps[..4], TRANSLATE), None);
    }

    fn decoded(code: &[u8]) -> Vec<Instruction> {
        Decoder::with_ip(64, code, 0x1000, DecoderOptions::NONE)
            .into_iter()
            .collect()
    }

    #[cfg(unix)]
    #[test]
    fn the_search_query_is_the_field_the_callee_copies_and_reads() {
        let code = [
            0x53, 0x48, 0x83, 0xec, 0x40, 0x48, 0x81, 0xc6, 0x88, 0x01, 0x00, 0x00, 0x48, 0x8d,
            0x7c, 0x24, 0x38, 0xe8, 0x00, 0x00, 0x00, 0x00, 0x4c, 0x89, 0xe7, 0x48, 0x8d, 0x7c,
            0x24, 0x38, 0xff, 0x15, 0x00, 0x01, 0x00, 0x00,
        ];

        let found = search_query_in(&decoded(&code), |_| Some(0xaaaa));

        assert_eq!(
            found,
            Some(SearchQuery {
                offset: 0x188,
                as_str: 0xaaaa,
            })
        );
        assert_eq!(
            search_query_in(&decoded(&code[..30]), |_| Some(0xaaaa)),
            None
        );
        assert_eq!(search_query_in(&decoded(&code), |_| None), None);
    }

    #[cfg(unix)]
    #[test]
    fn the_search_query_may_be_copied_by_a_store_before_it_is_read() {
        let code = [
            0x48, 0x81, 0xc6, 0x78, 0x01, 0x00, 0x00, 0x0f, 0x28, 0x06, 0x0f, 0x29, 0x44, 0x24,
            0x20, 0x48, 0x8d, 0x7c, 0x24, 0x20, 0xff, 0x15, 0x00, 0x01, 0x00, 0x00,
        ];
        let unfilled = [
            0x48, 0x81, 0xc6, 0x78, 0x01, 0x00, 0x00, 0x0f, 0x28, 0x06, 0x48, 0x8d, 0x7c, 0x24,
            0x20, 0xff, 0x15, 0x00, 0x01, 0x00, 0x00,
        ];

        assert_eq!(
            search_query_in(&decoded(&code), |_| Some(0xbbbb)),
            Some(SearchQuery {
                offset: 0x178,
                as_str: 0xbbbb,
            })
        );
        assert_eq!(search_query_in(&decoded(&unfilled), |_| Some(0xbbbb)), None);
    }
}
