use std::{
    collections::HashMap,
    ffi::c_void,
    panic::{AssertUnwindSafe, catch_unwind},
    process::{Command, Stdio},
    sync::{
        OnceLock,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use iced_x86::{Decoder, DecoderOptions, Instruction, Mnemonic, OpKind, Register};
use parking_lot::Mutex;
use serde_json::Value;
use tracing::warn;
use vibecord_control::{
    AboutView, ChoiceOption, Client, PluginView, Request, Response, Saved, SettingKindView,
    SettingView, UpdateView, setting_label,
};

use super::{
    asm,
    flex_style::{self, CellSetters},
    page_model::{
        self, BACK_ARGUMENT, CONFIG_ARGUMENT, DATA_ARGUMENT, NumberRow, PageLink, Role,
        SETTINGS_ARGUMENT, TextRow, UPDATE_ARGUMENT,
    },
    plugin_switches, silent_typing_button,
    text_field::{self, FieldKind, Handle, Placeholder, TextFieldKit},
    update_watch,
};
use crate::{
    hook::{HookError, InlineHook},
    image::MainImage,
    parts::Part,
};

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
const QUERY_MAX_LEN: usize = 256;
const SECTION_SPACER: &str = " ";
const PLUGINS_HEADING: &str = "Plugins";
const GRID_COLUMNS: usize = 2;
const GRID_CELL_PADDING: [[f32; 4]; GRID_COLUMNS] =
    [[0.75, 0.75, 0.75, 0.0], [0.75, 0.0, 0.75, 0.75]];
const ROW_PADDING: [f32; 4] = [0.5, 0.0, 0.5, 0.0];
const TEXT_FIELD_PADDING: [f32; 4] = [0.75, 0.0, 0.75, 0.0];
const SEARCH_FIELD_PADDING: [f32; 4] = [0.75, 0.0, 0.25, 0.0];
const LISTING_THREAD: &str = "vibecord-listing";
const INJECT_CACHE_KEY: &str = "vibecord/inject";
const OPENER: &str = "xdg-open";
const CLICK_DECODE_LIMIT: usize = 48;
const MAX_VTABLE_ALIGN: usize = 16;
const COLUMN_STYLES: usize = 2;
const PAGE_CALLS: usize = 3;
const PAGE_BEFORE_BYTES: usize = 0x80;
const PAGE_AFTER_BYTES: usize = 0x400;
const RESYNC_OFFSETS: usize = 16;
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

const CONTROL_TIMEOUT: Duration = Duration::from_millis(250);
const PLUGINS_FRESH_FOR: Duration = Duration::from_secs(2);
const SHARED_FOREVER: usize = 1 << 40;
const SCRATCH_BYTES: usize = 0x1000;
const BACK_GAP_REMS: f32 = 0.5;
const SEARCH_FIELD_OWNER: &str = "";
const SEARCH_FIELD_KEY: &str = "plugin-search";
const SEARCH_FIELD_ID: &str = "vibecord-plugin-search";
const SEARCH_PLACEHOLDER: Placeholder = Placeholder {
    key: "VIBECORD_PLUGIN_SEARCH_PLACEHOLDER",
    text: "Search plugins",
};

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
pub struct Heading {
    pub make: usize,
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

fn stack_lea_rdi(instruction: &Instruction) -> Option<u64> {
    (instruction.mnemonic() == Mnemonic::Lea
        && instruction.op0_register() == Register::RDI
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
                && instruction.op0_register() == Register::RSI
                && is_immediate(instruction.op1_kind())
        })?;
    let offset = usize::try_from(instructions[add].immediate(1)).ok()?;
    let after = &instructions[add + 1..];

    let as_str = after.windows(2).enumerate().find_map(|(at, pair)| {
        let copy = stack_lea_rdi(&pair[0])?;
        let calls_slot = pair[1].mnemonic() == Mnemonic::Call && pair[1].is_ip_rel_memory_operand();
        let filled = after[..at]
            .iter()
            .any(|earlier| stack_lea_rdi(earlier) == Some(copy) || stores_to_stack(earlier, copy));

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
                read_usize(image, slot_call.ip_rel_memory_address() as usize)
                    .filter(|target| image.is_code(*target))
            })?;

            Some(SearchFilter { function, query })
        })
}

fn read_usize(image: &MainImage, address: usize) -> Option<usize> {
    let bytes = image.readable(address, 8)?;

    Some(u64::from_le_bytes(bytes.try_into().ok()?) as usize)
}

fn decode(image: &MainImage, at: usize, bytes: usize) -> Vec<Instruction> {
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
                read_usize(image, instruction.ip_rel_memory_address() as usize)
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
            if instruction.op0_register() == Register::RDI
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
    let Some(size) = read_usize(image, address + 8) else {
        return false;
    };
    let Some(align) = read_usize(image, address + 16) else {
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
        make: after.next()??,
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
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SiteRoles {
    pub label: Option<usize>,
    pub rich_translate: Option<usize>,
    pub description: Option<usize>,
}

pub fn site_roles(calls: &[SiteCall], switch: usize, translate: usize) -> SiteRoles {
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

fn stub_target(image: &MainImage, function: usize) -> usize {
    let Some(first) = decode(image, function, 15).into_iter().next() else {
        return function;
    };

    let through_slot = first.mnemonic() == Mnemonic::Jmp && first.is_ip_rel_memory_operand();

    through_slot
        .then(|| read_usize(image, first.ip_rel_memory_address() as usize))
        .flatten()
        .filter(|target| image.is_code(*target))
        .unwrap_or(function)
}

fn call_target(image: &MainImage, instruction: &Instruction) -> Option<usize> {
    if instruction.mnemonic() != Mnemonic::Call {
        return None;
    }

    let target = if instruction.is_ip_rel_memory_operand() {
        read_usize(image, instruction.ip_rel_memory_address() as usize)?
    } else if instruction.op0_kind() == OpKind::NearBranch64 {
        instruction.near_branch64() as usize
    } else {
        return None;
    };

    image.is_code(target).then(|| stub_target(image, target))
}

fn writes(instruction: &Instruction, register: Register) -> bool {
    instruction.op_count() > 0
        && instruction.op0_kind() == OpKind::Register
        && instruction.op0_register() == register
}

fn loads_hash(instruction: &Instruction) -> bool {
    writes(instruction, Register::RCX) && instruction.op1_kind() == OpKind::Immediate64
}

fn loads_rdi_from_memory(instruction: &Instruction) -> bool {
    instruction.mnemonic() == Mnemonic::Mov
        && writes(instruction, Register::RDI)
        && instruction.op1_kind() == OpKind::Memory
        && !instruction.is_ip_rel_memory_operand()
}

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
                && before.iter().any(|setup| writes(setup, Register::RSI));

            converts.then(|| target(call)).flatten()
        })
        .collect()
}

pub fn is_element_copy(instructions: &[Instruction]) -> bool {
    let [first, copies @ .., last] = instructions else {
        return false;
    };

    let moves_out = first.mnemonic() == Mnemonic::Mov
        && writes(first, Register::RAX)
        && first.op1_kind() == OpKind::Register
        && first.op1_register() == Register::RDI;
    let copies_words = copies.len() == ELEMENT_COPY_MOVES
        && copies.iter().all(|copy| {
            let through = if copy.op0_kind() == OpKind::Memory {
                Register::RDI
            } else {
                Register::RSI
            };

            matches!(copy.mnemonic(), Mnemonic::Movups | Mnemonic::Movaps)
                && copy.memory_base() == through
                && copy.memory_displacement64() < ELEMENT_BYTES as u64
        });

    moves_out && copies_words && last.mnemonic() == Mnemonic::Ret
}

fn decode_function(image: &MainImage, at: usize, bytes: usize) -> Vec<Instruction> {
    decode(image, at, bytes)
        .into_iter()
        .take_while(|instruction| instruction.mnemonic() != Mnemonic::Ret)
        .collect()
}

fn takes_any_element(image: &MainImage, child: usize) -> bool {
    let first_slot = decode_function(image, child, CHILD_DECODE_BYTES)
        .iter()
        .find_map(text_field::slot_call)
        .and_then(|slot| read_usize(image, slot))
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
            writes(instruction, Register::EDX) && instruction.op1_kind() == OpKind::Immediate32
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

fn decode_before(image: &MainImage, site: usize, bytes: usize) -> Vec<Instruction> {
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

fn resolve_page(image: &MainImage, translate: usize) -> Option<PageAnchor> {
    let keys = image.find_data(HEADING_ANCHOR);
    let [site] = image.lea_references(&keys)[..] else {
        return None;
    };

    let before: Vec<Step> = decode_before(image, site, PAGE_BEFORE_BYTES)
        .iter()
        .filter_map(|instruction| step_of(image, instruction))
        .collect();
    let picks = pick_page(&before).part("picks")?;

    let after = decode(image, site, PAGE_AFTER_BYTES);
    let after_steps: Vec<Step> = after
        .iter()
        .filter_map(|instruction| step_of(image, instruction))
        .collect();

    let into_any =
        vote_unanimous(element_calls(&after, |call| call_target(image, call))).part("into any")?;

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

    Some(PageAnchor {
        picks,
        heading: pick_heading(&after_steps, translate),
        into_any,
        child,
    })
}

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
                    writes(instruction, Register::EDX)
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

fn seeded_switch(image: &MainImage) -> Option<usize> {
    let ballots = SWITCH_SEEDS.iter().flat_map(|seed| {
        let ids = image.find_data(seed);

        image
            .lea_references(&ids)
            .into_iter()
            .filter_map(|site| switch_call_after(image, site, seed.len()))
            .collect::<Vec<_>>()
    });

    vote(ballots, 1)
}

fn switch_call_after(image: &MainImage, site: usize, len: usize) -> Option<usize> {
    let following = decode(image, site, SEED_REACH * 15);
    let lea = following.first()?;

    if !writes(lea, Register::RSI) {
        return None;
    }

    let rest = following.get(1..SEED_REACH)?;
    let call_at = rest
        .iter()
        .position(|instruction| instruction.mnemonic() == Mnemonic::Call)?;

    let sets_len = rest[..call_at].iter().any(|setup| {
        writes(setup, Register::EDX)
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
                .find(|setup| writes(setup, Register::RCX))
                .is_some_and(loads_hash);

            Some(SiteCall { target, hashed })
        })
        .take(SITE_CALLS)
        .collect()
}

fn site_click_slot(image: &MainImage, calls: &[SiteCall], label: usize) -> Option<usize> {
    let after_label = calls.iter().position(|call| call.target == label)? + 1;

    calls[after_label..].iter().find_map(|call| {
        let code = decode(image, call.target, CLICK_DECODE_LIMIT * 15);

        click_slot_in(&code, |vtable| looks_like_vtable(image, vtable))
    })
}

fn resolve_switch(
    image: &MainImage,
    translate: usize,
    element: &SwitchElement,
) -> Option<SwitchPicks> {
    let switch = seeded_switch(image).part("switch")?;

    let slots = image.words_within(switch..switch + 1);
    let sites: Vec<Vec<SiteCall>> = image
        .call_references(&slots)
        .into_iter()
        .map(|site| site_calls(image, site))
        .collect();

    let roles: Vec<SiteRoles> = sites
        .iter()
        .map(|calls| site_roles(calls, switch, translate))
        .collect();

    let label = vote(roles.iter().filter_map(|roles| roles.label), MIN_VOTES).part("label")?;
    let rich_translate = vote(
        roles.iter().filter_map(|roles| roles.rich_translate),
        MIN_VOTES,
    )
    .part("rich translate")?;
    let field_size = tail_copy(image, label).part("field size")?;

    let description = vote(
        roles
            .iter()
            .filter(|roles| roles.rich_translate == Some(rich_translate))
            .filter_map(|roles| roles.description)
            .filter(|setter| is_plain_field_setter(image, *setter, field_size)),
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
        search: resolve_search(image).part("search"),
        flex: flex_style::resolve(image, picks.column[1]).part("flex setters"),
        into_element: Some(page.into_any),
        text_field: text_field::resolve(image).part("text field"),
    })
}

static KIT: OnceLock<ViewKit> = OnceLock::new();
static PLUGINS: Mutex<Option<Listing>> = Mutex::new(None);
static TEXTS: Mutex<Option<HashMap<String, &'static RowText>>> = Mutex::new(None);
static QUERY: Mutex<String> = Mutex::new(String::new());
static SEARCH_ORIGINAL: AtomicUsize = AtomicUsize::new(0);
static HEADINGS: Mutex<Option<HashMap<String, (&'static str, &'static str)>>> = Mutex::new(None);
static IDS: Mutex<Option<HashMap<String, &'static str>>> = Mutex::new(None);
static OPEN: Mutex<Option<String>> = Mutex::new(None);
static LINKS_READY: AtomicBool = AtomicBool::new(false);
static WINDOW: AtomicUsize = AtomicUsize::new(0);
static REFRESH: AtomicUsize = AtomicUsize::new(0);
static LISTING_REQUESTED: AtomicBool = AtomicBool::new(false);
static PROVIDER_DATA: u8 = 1;

pub fn kit() -> Option<ViewKit> {
    KIT.get().copied()
}

pub fn install_kit(kit: ViewKit) {
    let _ = KIT.set(kit);
}

pub fn provider(role: Role) -> Option<(usize, usize)> {
    KIT.get()?;

    let build: extern "C-unwind" fn() -> usize = match role {
        Role::Combined => build_combined,
        Role::Plugins => build_plugins,
        Role::Themes => build_themes,
        Role::About => build_about,
    };

    Some((
        &PROVIDER_DATA as *const u8 as usize,
        build as *const () as usize,
    ))
}

#[repr(C)]
pub struct MessageDefault {
    text: *const u8,
    len: usize,
    tag: u64,
    reserved: u64,
}

const STATIC_TEXT_TAG: u64 = 1;

const BORROWED_TEXT: usize = usize::MAX;

struct GridCell {
    checked: bool,
    text: &'static RowText,
}

#[repr(C)]
struct MessageArgument {
    name: *const u8,
    name_len: usize,
    value: [usize; 3],
}

#[repr(C)]
struct Shared<T> {
    strong: usize,
    weak: usize,
    value: T,
}

#[repr(C)]
struct ToggleVtable {
    drop_in_place: extern "C" fn(*mut usize),
    size: usize,
    align: usize,
    call_once: Toggle,
    call_mut: Toggle,
    call: Toggle,
}

type Toggle = extern "C-unwind" fn(*const usize, u8, *mut c_void, *mut c_void);

extern "C" fn keep(_: *mut usize) {}

static TOGGLE_VTABLE: ToggleVtable = ToggleVtable {
    drop_in_place: keep,
    size: size_of::<usize>(),
    align: align_of::<usize>(),
    call_once: toggle,
    call_mut: toggle,
    call: toggle,
};

static INJECT_VTABLE: ToggleVtable = ToggleVtable {
    drop_in_place: keep,
    size: size_of::<usize>(),
    align: align_of::<usize>(),
    call_once: flip_inject,
    call_mut: flip_inject,
    call: flip_inject,
};

static UPDATES_VTABLE: ToggleVtable = ToggleVtable {
    drop_in_place: keep,
    size: size_of::<usize>(),
    align: align_of::<usize>(),
    call_once: flip_updates,
    call_mut: flip_updates,
    call: flip_updates,
};

static SETTING_VTABLE: ToggleVtable = ToggleVtable {
    drop_in_place: keep,
    size: size_of::<usize>(),
    align: align_of::<usize>(),
    call_once: flip_setting,
    call_mut: flip_setting,
    call: flip_setting,
};

static VALUE_VTABLE: ToggleVtable = ToggleVtable {
    drop_in_place: keep,
    size: size_of::<usize>(),
    align: align_of::<usize>(),
    call_once: pick_value,
    call_mut: pick_value,
    call: pick_value,
};

struct SettingTarget {
    plugin: String,
    key: String,
}

struct ValueTarget {
    plugin: String,
    key: String,
    value: Value,
    send_when: bool,
}

struct RowText {
    switch_id: &'static str,
    name_key: &'static str,
    name: &'static str,
    description_key: &'static str,
    description: &'static str,
    links: &'static [(&'static str, &'static str)],
    handler: usize,
}

fn leak(text: String) -> &'static str {
    Box::leak(text.into_boxed_str())
}

pub fn static_id(text: String) -> &'static str {
    let mut ids = IDS.lock();

    let ids = ids.get_or_insert_with(HashMap::new);

    if let Some(known) = ids.get(&text) {
        return known;
    }

    let leaked = leak(text.clone());

    ids.insert(text, leaked);

    leaked
}

pub fn message_hash(key: &str) -> u64 {
    key.bytes().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
    })
}

fn description_key(plugin: &PluginView, part: &str, description: &str) -> String {
    let key = message_key(&plugin.id, part);

    if !plugin.faulted {
        return key;
    }

    format!("{key}_{:016X}", message_hash(description))
}

pub fn message_key(plugin: &str, part: &str) -> String {
    let id: String = plugin
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_uppercase()
            } else {
                '_'
            }
        })
        .collect();

    format!("VIBECORD_PLUGIN_{id}_{part}")
}

struct RowSpec {
    cache_key: String,
    switch_id: String,
    name_key: String,
    name: String,
    description_key: String,
    description: String,
    links: Vec<(&'static str, String)>,
}

impl RowSpec {
    fn plugin(plugin: &PluginView) -> Self {
        let linked = links_ready();
        let description = page_model::card_description(plugin, linked);

        Self {
            cache_key: format!("card/{}", plugin.id),
            switch_id: format!("vibecord-switch-{}", plugin.id),
            name_key: message_key(&plugin.id, "NAME"),
            name: plugin.name.clone(),
            description_key: description_key(plugin, "CARD_DESCRIPTION", &description),
            description,
            links: vec![(SETTINGS_ARGUMENT, PageLink::Plugin(plugin.id.clone()).url())],
        }
    }

    fn opened(plugin: &PluginView) -> Self {
        let description = page_model::open_description(
            plugin,
            links_ready() && !back_row_available(),
            text_fields_ready(),
        );

        Self {
            cache_key: format!("open/{}", plugin.id),
            switch_id: format!("vibecord-switch-{}", plugin.id),
            name_key: message_key(&plugin.id, "NAME"),
            name: plugin.name.clone(),
            description_key: description_key(plugin, "OPEN_DESCRIPTION", &description),
            description,
            links: vec![(BACK_ARGUMENT, PageLink::Plugins.url())],
        }
    }

    fn inject() -> Self {
        Self {
            cache_key: INJECT_CACHE_KEY.to_owned(),
            switch_id: "vibecord-switch-inject".to_owned(),
            name_key: "VIBECORD_INJECT_NAME".to_owned(),
            name: "In-client integration".to_owned(),
            description_key: "VIBECORD_INJECT_DESCRIPTION".to_owned(),
            description: page_model::inject_description(links_ready()),
            links: vec![
                (CONFIG_ARGUMENT, PageLink::OpenConfig.url()),
                (DATA_ARGUMENT, PageLink::OpenData.url()),
            ],
        }
    }

    fn updates(update: &UpdateView) -> Self {
        let description = page_model::update_description(&update.stage, links_ready());
        let hash = message_hash(&description);

        Self {
            cache_key: format!("vibecord/updates/{hash:016X}"),
            switch_id: "vibecord-switch-updates".to_owned(),
            name_key: "VIBECORD_UPDATES_NAME".to_owned(),
            name: "Automatic updates".to_owned(),
            description_key: format!("VIBECORD_UPDATES_DESCRIPTION_{hash:016X}"),
            description,
            links: vec![(UPDATE_ARGUMENT, PageLink::Update.url())],
        }
    }

    fn setting(plugin: &PluginView, setting: &SettingView) -> Self {
        let part = setting_part(&setting.key);

        Self {
            cache_key: format!("{}/{}", plugin.id, setting.key),
            switch_id: format!("vibecord-switch-{}-{}", plugin.id, setting.key),
            name_key: message_key(&plugin.id, &format!("{part}_NAME")),
            name: setting_label(&setting.key),
            description_key: message_key(&plugin.id, &format!("{part}_DESCRIPTION")),
            description: page_model::rich_escape(&setting.description),
            links: Vec::new(),
        }
    }
}

impl RowSpec {
    fn option(plugin: &PluginView, setting: &SettingView, option: &ChoiceOption) -> Self {
        let value = &option.value;
        let part = format!("{}_{}", setting_part(&setting.key), setting_part(value));

        Self {
            cache_key: format!("{}/{}/{value}", plugin.id, setting.key),
            switch_id: format!("vibecord-switch-{}-{}-{value}", plugin.id, setting.key),
            name_key: message_key(&plugin.id, &format!("{part}_NAME")),
            name: page_model::option_label(setting, option),
            description_key: message_key(&plugin.id, &format!("{part}_DESCRIPTION")),
            description: page_model::rich_escape(&setting.description),
            links: Vec::new(),
        }
    }

    fn list_option(
        plugin: &PluginView,
        setting: &SettingView,
        option: &ChoiceOption,
        next: &Value,
    ) -> Self {
        let value = &option.value;
        let part = format!("{}_{}", setting_part(&setting.key), setting_part(value));

        Self {
            cache_key: format!(
                "{}/{}/{value}/{:016X}",
                plugin.id,
                setting.key,
                message_hash(&next.to_string())
            ),
            switch_id: format!("vibecord-switch-{}-{}-{value}", plugin.id, setting.key),
            name_key: message_key(&plugin.id, &format!("{part}_NAME")),
            name: page_model::option_label(setting, option),
            description_key: message_key(&plugin.id, &format!("{part}_DESCRIPTION")),
            description: page_model::rich_escape(&setting.description),
            links: Vec::new(),
        }
    }

    fn number(plugin: &PluginView, setting: &SettingView, row: NumberRow) -> Self {
        let value = setting.value.as_i64().unwrap_or_default();
        let part = format!("{}_{}", setting_part(&setting.key), value.unsigned_abs());

        Self {
            cache_key: format!("{}/{}", plugin.id, setting.key),
            switch_id: format!("vibecord-switch-{}-{}", plugin.id, setting.key),
            name_key: message_key(&plugin.id, &format!("{part}_NAME")),
            name: row.label,
            description_key: message_key(&plugin.id, &format!("{part}_DESCRIPTION")),
            description: row.description,
            links: row
                .links
                .into_iter()
                .map(|link| {
                    let url = PageLink::SetNumber {
                        plugin: plugin.id.clone(),
                        key: setting.key.clone(),
                        value: link.value,
                    }
                    .url();

                    (link.argument, url)
                })
                .collect(),
        }
    }
}

impl RowSpec {
    fn text(plugin: &PluginView, setting: &SettingView, row: TextRow) -> Self {
        let value = setting.value.as_str().unwrap_or_default();
        let part = format!(
            "{}_{:016X}",
            setting_part(&setting.key),
            message_hash(value)
        );

        Self {
            cache_key: format!("{}/{}", plugin.id, setting.key),
            switch_id: format!("vibecord-switch-{}-{}", plugin.id, setting.key),
            name_key: message_key(&plugin.id, &format!("{part}_NAME")),
            name: row.label,
            description_key: message_key(&plugin.id, &format!("{part}_DESCRIPTION")),
            description: row.description,
            links: Vec::new(),
        }
    }
}

fn text_fields_ready() -> bool {
    KIT.get().is_some_and(|kit| kit.text_field.is_some())
}

fn save_text(plugin: &str, key: &str, text: String) {
    send_value(plugin, key, Value::String(text));
}

fn setting_part(key: &str) -> String {
    let key: String = key
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_uppercase()
            } else {
                '_'
            }
        })
        .collect();

    format!("SETTING_{key}")
}

fn row_text(spec: RowSpec, handler_value: impl FnOnce() -> usize) -> &'static RowText {
    let mut texts = TEXTS.lock();

    let texts = texts.get_or_insert_with(HashMap::new);

    if let Some(known) = texts.get(&spec.cache_key)
        && known.name == spec.name
        && known.description == spec.description
    {
        return known;
    }

    let handler = Box::leak(Box::new(Shared {
        strong: SHARED_FOREVER,
        weak: SHARED_FOREVER,
        value: handler_value(),
    }));

    let text: &'static RowText = Box::leak(Box::new(RowText {
        switch_id: leak(spec.switch_id),
        name_key: leak(spec.name_key),
        name: leak(spec.name),
        description_key: leak(spec.description_key),
        description: leak(spec.description),
        links: Box::leak(
            spec.links
                .into_iter()
                .map(|(name, url)| (name, leak(url)))
                .collect(),
        ),
        handler: handler as *mut Shared<usize> as usize,
    }));

    texts.insert(spec.cache_key, text);

    text
}

fn plugin_row(index: usize, plugin: &PluginView) -> &'static RowText {
    row_text(RowSpec::plugin(plugin), || index)
}

fn opened_row(index: usize, plugin: &PluginView) -> &'static RowText {
    row_text(RowSpec::opened(plugin), || index)
}

fn inject_row() -> &'static RowText {
    row_text(RowSpec::inject(), || 0)
}

fn updates_row(update: &UpdateView) -> &'static RowText {
    row_text(RowSpec::updates(update), || 0)
}

pub fn links_ready() -> bool {
    LINKS_READY.load(Ordering::Acquire)
}

pub fn enable_links() {
    LINKS_READY.store(true, Ordering::Release);
}

pub fn install_refresh(refresh: usize) {
    REFRESH.store(refresh, Ordering::Release);
}

type Refresh = extern "C-unwind" fn(*mut c_void);

pub fn refresh_window(window: *mut c_void) {
    let refresh = REFRESH.load(Ordering::Acquire);

    if refresh != 0 && !window.is_null() {
        function::<Refresh>(refresh)(window);
    }
}

fn back_row_available() -> bool {
    KIT.get().is_some_and(|kit| kit.flex.is_some()) && silent_typing_button::back_button_available()
}

pub fn close_plugin(window: *mut c_void) {
    *OPEN.lock() = None;

    refresh_window(window);
}

pub fn redraw() {
    let refresh = REFRESH.load(Ordering::Acquire);
    let window = WINDOW.load(Ordering::Acquire);

    if refresh != 0 && window != 0 {
        function::<Refresh>(refresh)(window as *mut c_void);
    }
}

fn open_path(path: &std::path::Path) {
    let spawned = Command::new(OPENER)
        .arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();

    match spawned {
        Ok(mut child) => {
            std::thread::spawn(move || child.wait());
        }

        Err(error) => {
            warn!(%error, path = %path.display(), "opening a path from the vibecord page failed")
        }
    }
}

pub fn follow(url: &str) -> bool {
    let Some(link) = PageLink::parse(url) else {
        return false;
    };

    match link {
        PageLink::Plugins => *OPEN.lock() = None,
        PageLink::Plugin(id) => *OPEN.lock() = Some(id),

        PageLink::OpenConfig => {
            if let Some(about) = about() {
                open_path(&about.config_file);
            }
        }

        PageLink::OpenData => {
            if let Some(about) = about() {
                open_path(&about.data_dir);
            }
        }

        PageLink::Update => update_watch::request_update(),

        PageLink::SetNumber { plugin, key, value } => send_value(&plugin, &key, Value::from(value)),
    }

    true
}

fn setting_row(plugin: &PluginView, setting: &SettingView) -> &'static RowText {
    row_text(RowSpec::setting(plugin, setting), || {
        let target = Box::leak(Box::new(SettingTarget {
            plugin: plugin.id.clone(),
            key: setting.key.clone(),
        }));

        target as *const SettingTarget as usize
    })
}

fn value_row(
    spec: RowSpec,
    plugin: &PluginView,
    key: &str,
    value: Value,
    send_when: bool,
) -> &'static RowText {
    row_text(spec, || {
        let target = Box::leak(Box::new(ValueTarget {
            plugin: plugin.id.clone(),
            key: key.to_owned(),
            value,
            send_when,
        }));

        target as *const ValueTarget as usize
    })
}

pub fn switch_settings(plugin: &PluginView) -> impl Iterator<Item = (&SettingView, bool)> {
    plugin
        .settings
        .iter()
        .filter(|_| plugin.enabled)
        .filter(|setting| setting.shown && matches!(setting.kind, SettingKindView::Bool { .. }))
        .filter_map(|setting| Some((setting, setting.value.as_bool()?)))
}

pub struct Listed<'a> {
    pub index: usize,
    pub plugin: &'a PluginView,
    pub settings: Vec<(&'a SettingView, bool)>,
}

fn mentions(text: &str, needle: &str) -> bool {
    text.to_lowercase().contains(needle)
}

fn setting_mentions(setting: &SettingView, needle: &str) -> bool {
    mentions(&setting_label(&setting.key), needle)
        || mentions(&setting.key, needle)
        || mentions(&setting.description, needle)
}

pub fn listed<'a>(plugins: &'a [PluginView], query: &str) -> Vec<Listed<'a>> {
    let needle = query.trim().to_lowercase();

    let mut shown: Vec<Listed<'a>> = plugins
        .iter()
        .enumerate()
        .filter_map(|(index, plugin)| {
            let settings: Vec<(&SettingView, bool)> = switch_settings(plugin).collect();

            let named = needle.is_empty()
                || [&plugin.name, &plugin.id, &plugin.description]
                    .iter()
                    .any(|text| mentions(text, &needle));

            if named {
                return Some(Listed {
                    index,
                    plugin,
                    settings,
                });
            }

            plugin
                .settings
                .iter()
                .any(|setting| setting_mentions(setting, &needle))
                .then(|| Listed {
                    index,
                    plugin,
                    settings: settings
                        .into_iter()
                        .filter(|(setting, _)| setting_mentions(setting, &needle))
                        .collect(),
                })
        })
        .collect();

    shown.sort_by_cached_key(|listed| listed.plugin.name.to_lowercase());

    shown
}

pub fn query() -> String {
    QUERY.lock().clone()
}

pub fn searching() -> bool {
    !QUERY.lock().trim().is_empty()
}

pub fn search_lists_vibecord() -> bool {
    let query = QUERY.lock().clone();

    if query.trim().is_empty() {
        return true;
    }

    let found = PLUGINS
        .lock()
        .as_ref()
        .map(|listing| !listed(&listing.plugins, &query).is_empty());

    found.unwrap_or_else(|| {
        list_in_background();
        true
    })
}

fn list_in_background() {
    if LISTING_REQUESTED.swap(true, Ordering::AcqRel) {
        return;
    }

    let spawned = std::thread::Builder::new()
        .name(LISTING_THREAD.into())
        .spawn(|| {
            plugins();
            LISTING_REQUESTED.store(false, Ordering::Release);
        });

    if let Err(error) = spawned {
        warn!(%error, "starting the plugin listing for the settings search failed");
        LISTING_REQUESTED.store(false, Ordering::Release);
    }
}

pub fn plugins_heading(plugins: &[PluginView], shown: usize, query: &str) -> String {
    let query = query.trim();

    if query.is_empty() {
        let on = plugins.iter().filter(|plugin| plugin.enabled).count();

        return format!("Plugins · {on} of {} on", plugins.len());
    }

    match shown {
        0 => format!("No plugins match “{query}”"),
        1 => format!("1 plugin matches “{query}”"),
        shown => format!("{shown} plugins match “{query}”"),
    }
}

pub fn settings_heading(plugin: &PluginView) -> String {
    format!("{} settings", plugin.name)
}

fn fetch_listing() -> Option<Listing> {
    let mut client = Client::from_env(CONTROL_TIMEOUT)
        .inspect_err(|error| warn!(%error, "the vibecord page could not reach the control socket"))
        .ok()?;

    let plugins = client
        .plugins()
        .inspect_err(|error| warn!(%error, "listing plugins for the vibecord page failed"))
        .ok()?;

    plugin_switches::learn(&plugins);

    let about = client
        .about()
        .inspect_err(|error| warn!(%error, "asking the control socket about vibecord failed"))
        .ok();

    Some(Listing {
        plugins,
        about,
        fetched: Instant::now(),
    })
}

struct Listing {
    plugins: Vec<PluginView>,
    about: Option<AboutView>,
    fetched: Instant,
}

fn about() -> Option<AboutView> {
    PLUGINS
        .lock()
        .as_ref()
        .and_then(|listing| listing.about.clone())
}

pub fn learn_about(about: AboutView) -> bool {
    let mut cached = PLUGINS.lock();

    let Some(listing) = cached.as_mut() else {
        return false;
    };
    let changed = listing.about.as_ref() != Some(&about);

    listing.about = Some(about);

    changed
}

pub fn show_automatic_updates(enabled: bool) {
    if let Some(update) = PLUGINS
        .lock()
        .as_mut()
        .and_then(|listing| listing.about.as_mut())
        .and_then(|about| about.update.as_mut())
    {
        update.automatic = enabled;
    }
}

fn plugins() -> Vec<PluginView> {
    let mut cached = PLUGINS.lock();

    let stale = cached
        .as_ref()
        .is_none_or(|listing| listing.fetched.elapsed() >= PLUGINS_FRESH_FOR);

    if stale && let Some(listing) = fetch_listing() {
        *cached = Some(listing);
    }

    cached
        .as_ref()
        .map(|listing| listing.plugins.clone())
        .unwrap_or_default()
}

fn set_enabled(index: usize, enabled: bool) {
    let Some(plugin) = PLUGINS
        .lock()
        .as_ref()
        .and_then(|listing| listing.plugins.get(index))
        .map(|plugin| plugin.id.clone())
    else {
        return;
    };

    let answer = Client::from_env(CONTROL_TIMEOUT).and_then(|mut client| {
        client.send(&Request::SetEnabled {
            plugin: plugin.clone(),
            enabled,
        })
    });

    match answer {
        Ok(Response::Changed { plugin: view, .. }) => replace_plugin(view),
        Ok(other) => warn!(
            plugin,
            answer = other.name(),
            "the control socket refused a toggle"
        ),
        Err(error) => warn!(plugin, %error, "toggling a plugin from the vibecord page failed"),
    }
}

fn replace_plugin(view: PluginView) {
    plugin_switches::learn_one(&view);

    if let Some(slot) = PLUGINS.lock().as_mut().and_then(|listing| {
        listing
            .plugins
            .iter_mut()
            .find(|plugin| plugin.id == view.id)
    }) {
        *slot = view;
    }
}

fn send_value(plugin: &str, key: &str, value: Value) {
    let answer = Client::from_env(CONTROL_TIMEOUT).and_then(|mut client| {
        client.send(&Request::SetValue {
            plugin: plugin.to_owned(),
            key: key.to_owned(),
            value,
        })
    });

    match answer {
        Ok(Response::Changed { plugin, .. }) => replace_plugin(plugin),
        Ok(other) => warn!(
            plugin,
            key,
            answer = other.name(),
            "the control socket refused a setting change"
        ),
        Err(error) => warn!(
            plugin,
            key,
            %error,
            "changing a setting from the vibecord page failed"
        ),
    }
}

fn set_setting(target: &SettingTarget, checked: bool) {
    send_value(&target.plugin, &target.key, Value::Bool(checked));
}

extern "C-unwind" fn pick_value(
    target: *const usize,
    checked: u8,
    _window: *mut c_void,
    _cx: *mut c_void,
) {
    let target = unsafe { &*(*target as *const ValueTarget) };

    if (checked != 0) == target.send_when {
        let _ = catch_unwind(AssertUnwindSafe(|| {
            text_field::forget(&target.plugin, &target.key);
            send_value(&target.plugin, &target.key, target.value.clone())
        }));
    }
}

extern "C-unwind" fn flip_setting(
    target: *const usize,
    checked: u8,
    _window: *mut c_void,
    _cx: *mut c_void,
) {
    let target = unsafe { &*(*target as *const SettingTarget) };

    let _ = catch_unwind(AssertUnwindSafe(|| set_setting(target, checked != 0)));
}

fn set_inject(enabled: bool) {
    let answer =
        Client::from_env(CONTROL_TIMEOUT).and_then(|mut client| client.set_inject(enabled));

    match answer {
        Ok((about, saved)) => {
            if let Saved::SessionOnly { detail } = saved {
                warn!(detail, "the in-client switch could not be saved");
            }

            if let Some(listing) = PLUGINS.lock().as_mut() {
                listing.about = Some(about);
            }
        }

        Err(error) => warn!(%error, "changing the in-client switch from the vibecord page failed"),
    }
}

extern "C-unwind" fn flip_inject(
    _value: *const usize,
    checked: u8,
    _window: *mut c_void,
    _cx: *mut c_void,
) {
    let _ = catch_unwind(AssertUnwindSafe(|| set_inject(checked != 0)));
}

extern "C-unwind" fn flip_updates(
    _value: *const usize,
    checked: u8,
    _window: *mut c_void,
    _cx: *mut c_void,
) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        update_watch::set_automatic(checked != 0)
    }));
}

extern "C-unwind" fn toggle(
    index: *const usize,
    checked: u8,
    _window: *mut c_void,
    _cx: *mut c_void,
) {
    let index = unsafe { *index };

    let _ = catch_unwind(AssertUnwindSafe(|| set_enabled(index, checked != 0)));
}

#[repr(C, align(16))]
struct Scratch([u8; SCRATCH_BYTES]);

impl Scratch {
    fn new() -> Box<Self> {
        Box::new(Self([0; SCRATCH_BYTES]))
    }

    fn at(&mut self) -> *mut u8 {
        self.0.as_mut_ptr()
    }
}

type Make = extern "C-unwind" fn(*mut u8, *const c_void) -> *mut u8;
type Restyle = extern "C-unwind" fn(*mut u8, *mut u8) -> *mut u8;
type NewSwitch = extern "C-unwind" fn(*mut u8, *const u8, usize, bool) -> *mut u8;
type Translate =
    extern "C-unwind" fn(*mut u8, *const u8, usize, u64, *const MessageDefault) -> *mut u8;
type RichTranslate = extern "C-unwind" fn(
    *mut u8,
    *const u8,
    usize,
    u64,
    *const MessageDefault,
    *const MessageArgument,
    usize,
) -> *mut u8;
type FieldBuilder = extern "C-unwind" fn(*mut u8, *const Handle) -> *mut u8;
type FieldId = extern "C-unwind" fn(*mut u8, *mut u8, *const u8, usize) -> *mut u8;
type Combine = extern "C-unwind" fn(*mut u8, *mut u8, *mut u8) -> *mut u8;

pub fn static_default(text: &'static str) -> MessageDefault {
    MessageDefault {
        text: text.as_ptr(),
        len: text.len(),
        tag: STATIC_TEXT_TAG,
        reserved: 0,
    }
}

fn function<T: Copy>(address: usize) -> T {
    assert_eq!(size_of::<T>(), size_of::<usize>());

    unsafe { std::mem::transmute_copy::<usize, T>(&address) }
}

struct Page {
    kit: ViewKit,
    app: *mut c_void,
    window: *mut c_void,
    column: Box<Scratch>,
    next: Box<Scratch>,
    switch: Box<Scratch>,
    text: Box<Scratch>,
    spare: Box<Scratch>,
    element: Box<Scratch>,
    keyed: Box<Scratch>,
}

impl Page {
    fn new(kit: ViewKit, app: *mut c_void, window: *mut c_void) -> Self {
        Self {
            kit,
            app,
            window,
            column: Scratch::new(),
            next: Scratch::new(),
            switch: Scratch::new(),
            text: Scratch::new(),
            spare: Scratch::new(),
            element: Scratch::new(),
            keyed: Scratch::new(),
        }
    }

    fn translate(&mut self, key: &'static str, text: &'static str) {
        function::<Translate>(self.kit.translate)(
            self.text.at(),
            key.as_ptr(),
            key.len(),
            message_hash(key),
            &static_default(text),
        );
    }

    fn translate_rich(
        &mut self,
        key: &'static str,
        text: &'static str,
        links: &'static [(&'static str, &'static str)],
    ) {
        let arguments: Vec<MessageArgument> = links
            .iter()
            .map(|(name, url)| MessageArgument {
                name: name.as_ptr(),
                name_len: name.len(),
                value: [BORROWED_TEXT, url.as_ptr() as usize, url.len()],
            })
            .collect();

        let pointer = if arguments.is_empty() {
            std::ptr::NonNull::<MessageArgument>::dangling().as_ptr()
        } else {
            arguments.as_ptr()
        };

        function::<RichTranslate>(self.kit.picks.rich_translate)(
            self.text.at(),
            key.as_ptr(),
            key.len(),
            message_hash(key),
            &static_default(text),
            pointer,
            arguments.len(),
        );
    }

    fn open_column(&mut self) {
        let picks = self.kit.picks;

        function::<Make>(picks.div)(self.next.at(), picks.location as *const c_void);
        function::<Restyle>(picks.column[0])(self.column.at(), self.next.at());
        function::<Restyle>(picks.column[1])(self.next.at(), self.column.at());
        std::mem::swap(&mut self.column, &mut self.next);
    }

    fn apply_field(&mut self, setter: usize) {
        function::<Combine>(setter)(self.spare.at(), self.switch.at(), self.text.at());

        unsafe {
            std::ptr::copy_nonoverlapping(
                self.spare.at(),
                self.switch.at(),
                self.kit.picks.field_size,
            );
        }
    }

    fn make_row(
        &mut self,
        checked: bool,
        text: &'static RowText,
        vtable: &'static ToggleVtable,
    ) -> Box<Scratch> {
        let picks = self.kit.picks;

        function::<NewSwitch>(picks.switch)(
            self.switch.at(),
            text.switch_id.as_ptr(),
            text.switch_id.len(),
            checked,
        );

        self.translate(text.name_key, text.name);
        self.apply_field(picks.label);

        self.translate_rich(text.description_key, text.description, text.links);
        self.apply_field(picks.description);

        unsafe {
            let slot = self.switch.at().add(self.kit.click_slot).cast::<usize>();

            slot.write_unaligned(text.handler);
            slot.add(1)
                .write_unaligned(vtable as *const ToggleVtable as usize);
        }

        let mut element = Scratch::new();

        function::<Restyle>(picks.row_element)(element.at(), self.switch.at());

        element
    }

    fn append(&mut self, element: &mut Scratch) {
        function::<Combine>(self.kit.picks.child)(self.next.at(), self.column.at(), element.at());
        std::mem::swap(&mut self.column, &mut self.next);
    }

    fn append_div(&mut self, div: &mut Scratch) {
        let mut element = Scratch::new();

        function::<Restyle>(self.kit.into_any)(element.at(), div.at());
        self.append(&mut element);
    }

    fn add_row(&mut self, checked: bool, text: &'static RowText, vtable: &'static ToggleVtable) {
        let mut element = self.make_row(checked, text, vtable);

        let Some(flex) = self.kit.flex else {
            self.append(&mut element);
            return;
        };

        let mut div = self.empty_div();
        let mut padded = Scratch::new();

        function::<Restyle>(flex.gutter)(padded.at(), div.at());
        flex.padding.write_rems(padded.at(), ROW_PADDING);
        function::<Combine>(self.kit.picks.child)(div.at(), padded.at(), element.at());
        self.append_div(&mut div);
    }

    fn empty_div(&mut self) -> Box<Scratch> {
        let picks = self.kit.picks;
        let mut element = Scratch::new();

        function::<Make>(picks.div)(element.at(), picks.location as *const c_void);

        element
    }

    fn add_grid_row(&mut self, flex: CellSetters, into_element: usize, cells: &[GridCell]) {
        let picks = self.kit.picks;

        let mut spare = self.empty_div();
        let mut row = Scratch::new();

        function::<Restyle>(picks.column[0])(row.at(), spare.at());

        for (index, padding) in GRID_CELL_PADDING.into_iter().enumerate() {
            let mut cell = self.empty_div();

            function::<Restyle>(flex.overflow_hidden)(spare.at(), cell.at());
            function::<Restyle>(flex.full_width)(cell.at(), spare.at());
            function::<Restyle>(flex.gutter)(spare.at(), cell.at());
            std::mem::swap(&mut cell, &mut spare);
            flex.padding.write_rems(cell.at(), padding);

            if let Some(shown) = cells.get(index) {
                let mut element = self.make_row(shown.checked, shown.text, &TOGGLE_VTABLE);

                function::<Combine>(picks.child)(spare.at(), cell.at(), element.at());
                std::mem::swap(&mut cell, &mut spare);
            }

            function::<Restyle>(into_element)(self.keyed.at(), cell.at());
            function::<Combine>(picks.child)(spare.at(), row.at(), self.keyed.at());
            std::mem::swap(&mut row, &mut spare);
        }

        self.append_div(&mut row);
    }

    fn add_heading_with_back(&mut self, heading: Heading, text: &str) {
        let Some(flex) = self.kit.flex else {
            self.add_heading(heading, text);
            return;
        };

        let mut button = Scratch::new();

        if !silent_typing_button::back_button(button.at()) {
            self.add_heading(heading, text);
            return;
        }

        let picks = self.kit.picks;
        let (key, text) = heading_text(text);

        let mut first = self.empty_div();
        let mut second = Scratch::new();
        let mut wrapped = Scratch::new();

        function::<Restyle>(flex.gutter)(second.at(), first.at());
        flex.padding
            .write_rems(second.at(), [0.0, BACK_GAP_REMS, 0.0, 0.0]);
        function::<Combine>(picks.child)(first.at(), second.at(), button.at());
        function::<Restyle>(self.kit.into_any)(wrapped.at(), first.at());

        let mut row = self.empty_div();

        function::<Restyle>(picks.column[0])(second.at(), row.at());
        function::<Combine>(picks.child)(row.at(), second.at(), wrapped.at());

        self.translate(key, text);
        function::<Restyle>(heading.make)(self.element.at(), self.text.at());
        function::<Combine>(heading.append)(second.at(), row.at(), self.element.at());

        self.append_div(&mut second);
    }

    fn add_heading(&mut self, heading: Heading, text: &str) {
        let (key, text) = heading_text(text);

        self.translate(key, text);
        function::<Restyle>(heading.make)(self.element.at(), self.text.at());
        function::<Combine>(heading.append)(self.next.at(), self.column.at(), self.element.at());
        std::mem::swap(&mut self.column, &mut self.next);
    }

    fn add_spaced_heading(&mut self, text: &str) {
        let Some(heading) = self.kit.heading else {
            return;
        };

        self.add_heading(heading, SECTION_SPACER);
        self.add_heading(heading, text);
    }

    fn add_settings(&mut self, listed: &Listed) {
        for (setting, checked) in &listed.settings {
            self.add_row(
                *checked,
                setting_row(listed.plugin, setting),
                &SETTING_VTABLE,
            );
        }
    }

    fn add_setting(&mut self, plugin: &PluginView, setting: &SettingView) {
        match &setting.kind {
            SettingKindView::Bool { .. } => {
                if let Some(checked) = setting.value.as_bool() {
                    self.add_row(checked, setting_row(plugin, setting), &SETTING_VTABLE);
                }
            }

            SettingKindView::Choice { options, .. } => {
                for option in options {
                    let spec = RowSpec::option(plugin, setting, option);
                    let value = Value::String(option.value.clone());
                    let checked = setting.value == value;

                    let text = value_row(spec, plugin, &setting.key, value, true);

                    self.add_row(checked, text, &VALUE_VTABLE);
                }
            }

            SettingKindView::Integer { default, .. } => {
                let Some(row) = page_model::number_row(setting, links_ready()) else {
                    return;
                };
                let checked = setting.value.as_i64() != Some(*default);

                let spec = RowSpec::number(plugin, setting, row);
                let text = value_row(spec, plugin, &setting.key, Value::from(*default), false);

                self.add_row(checked, text, &VALUE_VTABLE);
            }

            SettingKindView::Text { .. } => self.add_text(plugin, setting),
            SettingKindView::List { options, .. } => self.add_list(plugin, setting, options),
        }
    }

    fn add_list(&mut self, plugin: &PluginView, setting: &SettingView, options: &[ChoiceOption]) {
        for option in options {
            let checked = page_model::list_contains(setting, &option.value);
            let next = page_model::list_toggled(setting, options, &option.value);

            let spec = RowSpec::list_option(plugin, setting, option, &next);
            let text = value_row(spec, plugin, &setting.key, next, !checked);

            self.add_row(checked, text, &VALUE_VTABLE);
        }
    }

    fn add_text(&mut self, plugin: &PluginView, setting: &SettingView) {
        let Some(fields) = self.kit.text_field else {
            return;
        };
        let Some(row) = page_model::text_row(setting) else {
            return;
        };

        let handle = text_field::field(
            &fields,
            &plugin.id,
            &setting.key,
            text_field::SETTING_PLACEHOLDER,
            self.app,
            self.window,
        );

        if let Some(typed) = text_field::read(&fields.reader, self.app, &handle) {
            text_field::observe(&plugin.id, &setting.key, typed, save_text);
        }

        let checked = row.changed;
        let default = Value::String(row.default.clone());

        let spec = RowSpec::text(plugin, setting, row);
        let text = value_row(spec, plugin, &setting.key, default, false);

        self.add_row(checked, text, &VALUE_VTABLE);

        let id = static_id(format!("vibecord-text-{}-{}", plugin.id, setting.key));

        self.add_field(fields, id, &handle, TEXT_FIELD_PADDING);
    }

    fn add_search_field(&mut self, field: Option<(TextFieldKit, &Handle)>) {
        if let Some((fields, handle)) = field {
            self.add_field(fields, SEARCH_FIELD_ID, handle, SEARCH_FIELD_PADDING);
        }
    }

    fn plugin_search(&mut self) -> Option<(TextFieldKit, Handle, String)> {
        let fields = self.kit.text_field?;
        let handle = text_field::field(
            &fields,
            SEARCH_FIELD_OWNER,
            SEARCH_FIELD_KEY,
            SEARCH_PLACEHOLDER,
            self.app,
            self.window,
        );

        let typed = text_field::read(&fields.reader, self.app, &handle).unwrap_or_default();

        Some((fields, handle, typed))
    }

    fn add_field(
        &mut self,
        fields: TextFieldKit,
        id: &'static str,
        handle: &Handle,
        padding: [f32; 4],
    ) {
        let mut builder = Scratch::new();
        let mut holder = Scratch::new();

        let mut div = self.empty_div();

        if let Some(flex) = self.kit.flex {
            let mut padded = Scratch::new();

            function::<Restyle>(flex.gutter)(padded.at(), div.at());
            flex.padding.write_rems(padded.at(), padding);
            div = padded;
        }

        match fields.field {
            FieldKind::Plain(plain) => {
                function::<FieldBuilder>(plain.new)(builder.at(), handle);
                function::<Combine>(plain.child)(holder.at(), div.at(), builder.at());
            }

            FieldKind::Search(search) => {
                let mut named = Scratch::new();

                function::<FieldBuilder>(search.builder)(builder.at(), handle);
                function::<FieldId>(search.with_id)(
                    named.at(),
                    builder.at(),
                    id.as_ptr(),
                    id.len(),
                );

                unsafe { named.at().add(search.flag_at).write(1) };

                function::<Combine>(search.child)(holder.at(), div.at(), named.at());
            }
        }

        function::<Restyle>(fields.element)(self.keyed.at(), holder.at());
        function::<Combine>(self.kit.picks.child)(
            self.next.at(),
            self.column.at(),
            self.keyed.at(),
        );
        std::mem::swap(&mut self.column, &mut self.next);
    }

    fn finish(mut self, out: *mut u8) {
        function::<Restyle>(self.kit.into_any)(out, self.column.at());
    }
}

fn heading_text(text: &str) -> (&'static str, &'static str) {
    let mut headings = HEADINGS.lock();

    let headings = headings.get_or_insert_with(HashMap::new);

    if let Some(known) = headings.get(text) {
        return *known;
    }

    let key = leak(format!("VIBECORD_PAGE_HEADING_{:016X}", message_hash(text)));
    let leaked = (key, leak(text.to_owned()));

    headings.insert(text.to_owned(), leaked);

    leaked
}

#[repr(C)]
struct StrParts {
    ptr: *const u8,
    len: usize,
}

type AsStr = extern "C-unwind" fn(*const u8) -> StrParts;

fn read_query(query: SearchQuery, settings: *const u8) -> Option<String> {
    let parts = function::<AsStr>(query.as_str)(unsafe { settings.add(query.offset) });

    if parts.ptr.is_null() || parts.len > QUERY_MAX_LEN {
        return None;
    }

    let bytes = unsafe { std::slice::from_raw_parts(parts.ptr, parts.len) };

    Some(String::from_utf8_lossy(bytes).into_owned())
}

type SearchFn = extern "C-unwind" fn(*mut u8, *const u8, usize, usize, usize, usize) -> *mut u8;

extern "C-unwind" fn search_detour(
    out: *mut u8,
    settings: *const u8,
    cx: usize,
    fourth: usize,
    fifth: usize,
    sixth: usize,
) -> *mut u8 {
    if let Some(search) = KIT.get().and_then(|kit| kit.search)
        && !settings.is_null()
        && let Ok(Some(query)) = catch_unwind(|| read_query(search.query, settings))
    {
        let mut current = QUERY.lock();

        if *current != query {
            *current = query;
            *OPEN.lock() = None;
        }
    }

    let original: SearchFn = function(SEARCH_ORIGINAL.load(Ordering::Acquire));

    original(out, settings, cx, fourth, fifth, sixth)
}

pub unsafe fn install_search(target: *mut u8) -> Result<InlineHook, HookError> {
    unsafe {
        InlineHook::install_with(target, search_detour as *const u8, |trampoline| {
            SEARCH_ORIGINAL.store(trampoline as usize, Ordering::Release);
        })
    }
}

type DrawFn = extern "C-unwind" fn(*mut u8, *mut c_void, *mut c_void, *mut c_void);

extern "C-unwind" fn build_combined() -> usize {
    draw_combined as DrawFn as usize
}

extern "C-unwind" fn build_plugins() -> usize {
    draw_plugins as DrawFn as usize
}

extern "C-unwind" fn build_themes() -> usize {
    draw_themes as DrawFn as usize
}

extern "C-unwind" fn build_about() -> usize {
    draw_about as DrawFn as usize
}

extern "C-unwind" fn draw_combined(
    out: *mut u8,
    view: *mut c_void,
    window: *mut c_void,
    cx: *mut c_void,
) {
    draw(Role::Combined, out, view, window, cx);
}

extern "C-unwind" fn draw_plugins(
    out: *mut u8,
    view: *mut c_void,
    window: *mut c_void,
    cx: *mut c_void,
) {
    draw(Role::Plugins, out, view, window, cx);
}

extern "C-unwind" fn draw_themes(
    out: *mut u8,
    view: *mut c_void,
    window: *mut c_void,
    cx: *mut c_void,
) {
    draw(Role::Themes, out, view, window, cx);
}

extern "C-unwind" fn draw_about(
    out: *mut u8,
    view: *mut c_void,
    window: *mut c_void,
    cx: *mut c_void,
) {
    draw(Role::About, out, view, window, cx);
}

fn draw(role: Role, out: *mut u8, _view: *mut c_void, window: *mut c_void, cx: *mut c_void) {
    let Some(kit) = KIT.get().copied() else {
        return;
    };

    WINDOW.store(window as usize, Ordering::Release);

    let app = unsafe { *cx.cast::<*mut c_void>() };
    let plugins = catch_unwind(plugins).unwrap_or_default();
    let sidebar_query = QUERY.lock().clone();
    let open = OPEN.lock().clone();

    let mut page = Page::new(kit, app, window);

    page.open_column();

    let opened = page_model::shown_plugin(&plugins, open.as_deref()).and_then(|plugin| {
        Some((
            plugins.iter().position(|known| known.id == plugin.id)?,
            plugin,
        ))
    });

    let search = (role == Role::Plugins && kit.heading.is_some() && opened.is_none())
        .then(|| page.plugin_search())
        .flatten();
    let query = match &search {
        Some((_, _, typed)) if !typed.trim().is_empty() => typed.clone(),
        _ => sidebar_query,
    };

    match (role, kit.heading, opened) {
        (Role::Themes, Some(heading), _) => draw_themes_page(&mut page, heading),
        (Role::About, Some(heading), _) => draw_status(&mut page, heading, &plugins),
        (_, None, _) => draw_plain(&mut page, &plugins, &query),
        (_, Some(heading), Some((index, plugin))) => draw_opened(&mut page, heading, index, plugin),

        (Role::Plugins, Some(heading), None) => {
            let field = search.as_ref().map(|(fields, handle, _)| (*fields, handle));

            if query.trim().is_empty() {
                page.add_heading(heading, &plugins_heading(&plugins, plugins.len(), ""));
                page.add_search_field(field);
                draw_grid(&mut page, &plugins);
            } else {
                draw_search(&mut page, heading, &plugins, &query, field);
            }
        }

        (_, Some(heading), None) if !query.trim().is_empty() => {
            draw_search(&mut page, heading, &plugins, &query, None)
        }

        (_, Some(heading), None) => {
            draw_status(&mut page, heading, &plugins);
            page.add_spaced_heading(PLUGINS_HEADING);
            draw_grid(&mut page, &plugins);
        }
    }

    page.finish(out);
}

fn draw_plain(page: &mut Page, plugins: &[PluginView], query: &str) {
    for listed in listed(plugins, query) {
        page.add_row(
            page_model::switched_on(listed.plugin),
            plugin_row(listed.index, listed.plugin),
            &TOGGLE_VTABLE,
        );
        page.add_settings(&listed);
    }
}

fn draw_opened(page: &mut Page, heading: Heading, index: usize, plugin: &PluginView) {
    page.add_heading_with_back(heading, &settings_heading(plugin));
    page.add_row(
        page_model::switched_on(plugin),
        opened_row(index, plugin),
        &TOGGLE_VTABLE,
    );

    for setting in plugin.settings.iter().filter(|setting| setting.shown) {
        page.add_setting(plugin, setting);
    }
}

fn draw_themes_page(page: &mut Page, heading: Heading) {
    page.add_heading(heading, page_model::THEMES_HEADING);
    page.add_spaced_heading(page_model::THEMES_STUB[0]);

    for line in &page_model::THEMES_STUB[1..] {
        page.add_heading(heading, line);
    }
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| {
            i64::try_from(elapsed.as_millis()).unwrap_or(i64::MAX)
        })
}

fn draw_status(page: &mut Page, heading: Heading, plugins: &[PluginView]) {
    let about = about();

    page.add_heading(
        heading,
        &page_model::status_heading(about.as_ref(), plugins, now_ms()),
    );

    if let Some(about) = &about {
        page.add_row(about.inject, inject_row(), &INJECT_VTABLE);
    }

    if let Some(update) = about.as_ref().and_then(|about| about.update.as_ref()) {
        page.add_row(update.automatic, updates_row(update), &UPDATES_VTABLE);

        if update.stage.is_busy() {
            update_watch::watch();
        }
    }
}

fn draw_grid(page: &mut Page, plugins: &[PluginView]) {
    let shown = listed(plugins, "");

    let grid = page
        .kit
        .flex
        .zip(page.kit.into_element)
        .filter(|_| links_ready());

    let Some((flex, into_element)) = grid else {
        for listed in &shown {
            page.add_row(
                page_model::switched_on(listed.plugin),
                plugin_row(listed.index, listed.plugin),
                &TOGGLE_VTABLE,
            );
        }

        for listed in shown.iter().filter(|listed| !listed.settings.is_empty()) {
            page.add_spaced_heading(&settings_heading(listed.plugin));
            page.add_settings(listed);
        }

        return;
    };

    for pair in shown.chunks(GRID_COLUMNS) {
        let cells: Vec<GridCell> = pair
            .iter()
            .map(|listed| GridCell {
                checked: page_model::switched_on(listed.plugin),
                text: plugin_row(listed.index, listed.plugin),
            })
            .collect();

        page.add_grid_row(flex, into_element, &cells);
    }
}

fn draw_search(
    page: &mut Page,
    heading: Heading,
    plugins: &[PluginView],
    query: &str,
    field: Option<(TextFieldKit, &Handle)>,
) {
    let shown = listed(plugins, query);

    page.add_heading(heading, &plugins_heading(plugins, shown.len(), query));
    page.add_search_field(field);

    for listed in &shown {
        page.add_row(
            page_model::switched_on(listed.plugin),
            plugin_row(listed.index, listed.plugin),
            &TOGGLE_VTABLE,
        );
    }

    for listed in shown.iter().filter(|listed| !listed.settings.is_empty()) {
        page.add_spaced_heading(&settings_heading(listed.plugin));
        page.add_settings(listed);
    }
}

#[cfg(test)]
mod tests {
    use vibecord_control::UpdateStage;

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
        SiteCall { target, hashed }
    }

    #[test]
    fn a_switch_site_names_its_label_rich_translate_and_description() {
        let site = [
            site_call(SWITCH, false),
            site_call(TRANSLATE, true),
            site_call(0x202, false),
            site_call(0x203, false),
            site_call(0x204, true),
            site_call(0x205, false),
            site_call(0x206, false),
        ];
        let undescribed = [
            site_call(SWITCH, false),
            site_call(TRANSLATE, true),
            site_call(0x202, false),
            site_call(0x204, true),
            site_call(SWITCH, false),
        ];

        assert_eq!(
            site_roles(&site, SWITCH, TRANSLATE),
            SiteRoles {
                label: Some(0x202),
                rich_translate: Some(0x204),
                description: Some(0x205),
            }
        );
        assert_eq!(
            site_roles(&undescribed, SWITCH, TRANSLATE),
            SiteRoles {
                label: Some(0x202),
                rich_translate: Some(0x204),
                description: None,
            }
        );
        assert_eq!(
            site_roles(&site[..2], SWITCH, TRANSLATE),
            SiteRoles::default()
        );
    }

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
    fn the_updates_row_takes_new_keys_with_new_words() {
        let spec = |stage| {
            RowSpec::updates(&UpdateView {
                automatic: true,
                stage,
            })
        };

        let current = spec(UpdateStage::Current);
        let again = spec(UpdateStage::Current);
        let checking = spec(UpdateStage::Checking);

        assert_eq!(current.cache_key, again.cache_key);
        assert_eq!(current.description_key, again.description_key);
        assert_ne!(current.cache_key, checking.cache_key);
        assert_ne!(current.description_key, checking.description_key);
        assert_eq!(current.name_key, checking.name_key);
    }

    #[test]
    fn message_keys_are_stable_and_distinct() {
        assert_eq!(
            message_key("message-logger", "NAME"),
            "VIBECORD_PLUGIN_MESSAGE_LOGGER_NAME"
        );
        assert_ne!(
            message_hash("VIBECORD_PLUGIN_A_NAME"),
            message_hash("VIBECORD_PLUGIN_A_DESCRIPTION")
        );
    }

    fn plugin_with(enabled: bool) -> PluginView {
        let setting = |key: &str, kind: SettingKindView, value: Value| SettingView {
            shown: true,
            key: key.into(),
            description: format!("{key} description"),
            kind,
            value,
        };

        PluginView {
            id: "message-logger".into(),
            name: "Message Logger".into(),
            description: "Keeps deleted messages".into(),
            enabled,
            required: false,
            faulted: false,
            fault: None,
            settings: vec![
                setting(
                    "log_deletes",
                    SettingKindView::Bool { default: false },
                    Value::Bool(true),
                ),
                setting(
                    "cache_size",
                    SettingKindView::Integer {
                        min: 1,
                        max: 10,
                        default: 5,
                    },
                    Value::from(5),
                ),
                setting(
                    "ignore_bots",
                    SettingKindView::Bool { default: false },
                    Value::Bool(false),
                ),
                setting(
                    "broken",
                    SettingKindView::Bool { default: false },
                    Value::from("yes"),
                ),
            ],
        }
    }

    #[test]
    fn a_running_plugin_lists_its_switch_settings_in_order() {
        let plugin = plugin_with(true);

        let rows: Vec<(&str, bool)> = switch_settings(&plugin)
            .map(|(setting, checked)| (setting.key.as_str(), checked))
            .collect();

        assert_eq!(rows, [("log_deletes", true), ("ignore_bots", false)]);
        assert_eq!(switch_settings(&plugin_with(false)).count(), 0);
    }

    #[test]
    fn setting_rows_get_their_own_ids_keys_and_label() {
        let plugin = plugin_with(true);

        let spec = RowSpec::setting(&plugin, &plugin.settings[0]);

        assert_eq!(spec.cache_key, "message-logger/log_deletes");
        assert_eq!(
            spec.name_key,
            "VIBECORD_PLUGIN_MESSAGE_LOGGER_SETTING_LOG_DELETES_NAME"
        );
        assert_eq!(spec.name, "Log deletes");
        assert_eq!(spec.description, "log_deletes description");
        assert_ne!(spec.switch_id, RowSpec::plugin(&plugin).switch_id);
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
                make: 0x301,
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

    fn named(id: &str, name: &str, enabled: bool) -> PluginView {
        PluginView {
            id: id.into(),
            name: name.into(),
            description: format!("{name} does things"),
            enabled,
            required: false,
            faulted: false,
            fault: None,
            settings: Vec::new(),
        }
    }

    #[test]
    fn listing_sorts_by_name_and_keeps_each_plugins_own_index() {
        let plugins = vec![
            plugin_with(true),
            named("hide-quests", "Hide Quests", false),
            named("anonymise", "anonymiseFileNames", true),
        ];

        let shown: Vec<(usize, &str)> = listed(&plugins, "")
            .iter()
            .map(|listed| (listed.index, listed.plugin.name.as_str()))
            .collect();

        assert_eq!(
            shown,
            [
                (2, "anonymiseFileNames"),
                (1, "Hide Quests"),
                (0, "Message Logger")
            ]
        );
    }

    #[test]
    fn a_search_matches_names_descriptions_and_settings() {
        let plugins = vec![
            plugin_with(true),
            named("hide-quests", "Hide Quests", false),
        ];

        let by_name = listed(&plugins, "  QUESTS ");
        let by_setting = listed(&plugins, "bots");
        let by_description = listed(&plugins, "deleted");

        assert_eq!(by_name.len(), 1);
        assert_eq!(by_name[0].plugin.id, "hide-quests");
        assert_eq!(by_setting.len(), 1);
        assert_eq!(
            by_setting[0]
                .settings
                .iter()
                .map(|(setting, _)| setting.key.as_str())
                .collect::<Vec<_>>(),
            ["ignore_bots"]
        );
        assert_eq!(by_description[0].settings.len(), 2);
        assert!(listed(&plugins, "nothing like this").is_empty());
    }

    #[test]
    fn the_plugins_heading_counts_or_echoes_the_search() {
        let plugins = vec![
            plugin_with(true),
            named("hide-quests", "Hide Quests", false),
        ];

        assert_eq!(plugins_heading(&plugins, 2, ""), "Plugins · 1 of 2 on");
        assert_eq!(plugins_heading(&plugins, 0, "zz"), "No plugins match “zz”");
        assert_eq!(
            plugins_heading(&plugins, 1, "log "),
            "1 plugin matches “log”"
        );
        assert_eq!(plugins_heading(&plugins, 2, "e"), "2 plugins match “e”");
    }
}
