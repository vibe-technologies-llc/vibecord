use std::{
    collections::HashMap,
    ffi::c_void,
    sync::{
        Once,
        atomic::{AtomicUsize, Ordering, fence},
    },
    thread,
    time::{Duration, Instant},
};

use iced_x86::{Instruction, Mnemonic, OpKind, Register};
use parking_lot::Mutex;

use super::{asm::decode, settings_view::message_hash};
use crate::{image::MainImage, parts::Part, scan::Pattern};

pub const FIELD_ANCHOR: &[u8] = b"user-settings-search";
pub const READER_ANCHOR: &[u8] = b"text-input";
pub const PLAIN_TYPE_NAME: &[u8] = b"leyline::hosted::text_input::TextInput";

const CREATOR_PATTERN: &str =
    "48 81 ec ? ? 00 00 49 89 d4 48 89 f3 49 89 fe 48 ff 86 ? ? 00 00 4c 8d 7e 28";
const PUSH: std::ops::RangeInclusive<u8> = 0x50..=0x57;
const REX_B: u8 = 0x41;
const PUSH_RBP: u8 = 0x55;
const TEXT_ARGUMENT_REACH: usize = 4;
const MOST_PUSHES: usize = 8;
const PLAIN_NEW_PATTERN: &str = "53 48 89 fb 48 81 c7 ? ? ? ? ff 15";
const PLAIN_NEW_OFFSET_AT: usize = 7;
const PLAIN_NEW_CALL_AT: usize = 11;
const PLAIN_CHILD_PATTERN: &str = "41 56 53 48 83 ec 48 48 89 f3 49 89 fe 48 8d 05 ? ? ? ? 48 89 e7 \
     48 89 d6 48 89 c2 ff 15";
const PLAIN_CHILD_CALL_AT: usize = 0x1d;
const INTO_ELEMENT_DECODE: usize = 0x80;
const TYPE_NAME_LEN_WITHIN: usize = 3;
const CLONE_CALL_DECODE: usize = 0x20;
const HANDLE_LOAD_WITHIN: usize = 3;
const SLOT_CALL_LEN: usize = 6;
const FIELD_DECODE: usize = 0x200;
const NEIGHBOURHOOD: usize = 1 << 20;
const FOLLOWER_DECODE: usize = 0x60;
const FOLLOWER_WITHIN: usize = 16;
const CONTEXT_STORE_WITHIN: usize = 3;
const STATE_COPY_BYTES: usize = 0x1000;
pub const SETTING_PLACEHOLDER: Placeholder = Placeholder {
    key: "VIBECORD_TEXT_SETTING_PLACEHOLDER",
    text: "Type a new value",
};
const READER_REACH: usize = 0x300;
const READER_SYNC_TRIES: usize = 16;
const CREATOR_DECODE: usize = 0x400;
const ARGUMENTS_BEFORE_CALL: usize = 4;
const READER_SPAN: usize = 64;
const TYPE_ID_BYTES: usize = 16;
const SHARED_TEXT_WORDS: usize = 8;
const SAVE_AFTER: Duration = Duration::from_secs(1);
const SAVER_TICK: Duration = Duration::from_millis(200);
const SAVER_THREAD: &str = "vibecord-text-saver";

pub type Save = fn(&str, &str, String);

struct Field {
    handle: Handle,
    window: usize,
    seen: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Placeholder {
    pub key: &'static str,
    pub text: &'static str,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Typed {
    pub plugin: String,
    pub key: String,
    pub text: String,
    pub at: Instant,
}

static FIELDS: Mutex<Option<HashMap<(String, String), Field>>> = Mutex::new(None);
static TYPED: Mutex<Vec<Typed>> = Mutex::new(Vec::new());
static SAVER: Once = Once::new();

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FieldCalls {
    pub with_id: usize,
    pub flag_at: usize,
    pub child: usize,
    pub element: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PlainField {
    pub new: usize,
    pub child: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SearchField {
    pub builder: usize,
    pub with_id: usize,
    pub flag_at: usize,
    pub child: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FieldKind {
    Plain(PlainField),
    Search(SearchField),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Reader {
    pub handle_at: Option<usize>,
    pub entities_at: usize,
    pub lookup: usize,
    pub type_id_at: usize,
    pub type_id: [u64; 2],
    pub text: usize,
    pub as_str: usize,
    pub shared_tag: u8,
    pub drop_slow: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TextFieldKit {
    pub create: usize,
    pub field: FieldKind,
    pub element: usize,
    pub with_placeholder: Option<PlaceholderSetter>,
    pub reader: Reader,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlaceholderSetter {
    Message(usize),
    Text(usize),
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Handle([u64; 4]);

#[repr(C)]
struct Pair(usize, usize);

#[repr(C)]
struct SharedText([usize; SHARED_TEXT_WORDS]);

type Create = extern "C-unwind" fn(*mut Handle, *mut c_void, *mut c_void) -> *mut Handle;
type Lookup = extern "C-unwind" fn(*mut c_void, u32, u32) -> Pair;
type TypeIdOf = extern "C-unwind" fn(*mut [u64; 2], usize);
type ReadText = extern "C-unwind" fn(*mut SharedText, usize);
type AsStr = extern "C-unwind" fn(*const SharedText) -> Pair;
type DropSlow = extern "C-unwind" fn(*mut usize);
type WithPlaceholder =
    extern "C-unwind" fn(*mut StateCopy, usize, *const Message) -> *mut StateCopy;
type WithPlaceholderText =
    extern "C-unwind" fn(*mut StateCopy, usize, *const u8, usize) -> *mut StateCopy;

#[repr(C)]
struct Message {
    key: *const u8,
    key_len: usize,
    default: *const u8,
    default_len: usize,
    hash: u64,
}

#[repr(C, align(16))]
struct StateCopy([u8; STATE_COPY_BYTES]);

pub fn slot_call(instruction: &Instruction) -> Option<usize> {
    let calls_slot = instruction.mnemonic() == Mnemonic::Call
        && instruction.op0_kind() == OpKind::Memory
        && instruction.is_ip_rel_memory_operand();

    calls_slot.then(|| instruction.ip_rel_memory_address() as usize)
}

fn sets(instruction: &Instruction, register: Register) -> bool {
    instruction.op_count() > 0
        && instruction.op0_kind() == OpKind::Register
        && instruction.op0_register() == register
}

fn stores_one_byte(instruction: &Instruction) -> Option<usize> {
    let stores = instruction.mnemonic() == Mnemonic::Mov
        && instruction.op0_kind() == OpKind::Memory
        && instruction.memory_size() == iced_x86::MemorySize::UInt8
        && instruction.op1_kind() == OpKind::Immediate8
        && instruction.immediate8() == 1
        && !instruction.is_ip_rel_memory_operand();

    stores
        .then(|| usize::try_from(instruction.memory_displacement64()).ok())
        .flatten()
}

pub fn pick_field(
    instructions: &[Instruction],
    target: impl Fn(usize) -> Option<usize>,
) -> Option<FieldCalls> {
    let calls: Vec<(usize, usize)> = instructions
        .iter()
        .enumerate()
        .filter_map(|(index, instruction)| Some((index, slot_call(instruction)?)))
        .collect();

    let &(with_id_at, with_id) = calls.first()?;
    let (flag_index, flag_at) = instructions
        .iter()
        .enumerate()
        .skip(with_id_at)
        .find_map(|(index, instruction)| Some((index, stores_one_byte(instruction)?)))?;

    let child_at = calls.iter().position(|&(index, _)| {
        let arguments = &instructions[index.saturating_sub(ARGUMENTS_BEFORE_CALL)..index];

        index > flag_index
            && arguments
                .iter()
                .any(|instruction| sets(instruction, Register::RDX))
            && arguments
                .iter()
                .any(|instruction| sets(instruction, Register::RSI))
    })?;
    let (_, child) = calls[child_at];
    let &(_, element) = calls.get(child_at + 1)?;

    Some(FieldCalls {
        with_id: target(with_id)?,
        flag_at,
        child: target(child)?,
        element: target(element)?,
    })
}

pub fn slot_before(code: &[u8], site: usize) -> Option<usize> {
    let start = site.checked_sub(SLOT_CALL_LEN)?;
    let call = decode(code.get(code.len().checked_sub(SLOT_CALL_LEN)?..)?, start);

    match &call[..] {
        [instruction] if instruction.next_ip() as usize == site => slot_call(instruction),
        _ => None,
    }
}

fn lea_from_register(instruction: &Instruction) -> Option<usize> {
    let lea = instruction.mnemonic() == Mnemonic::Lea
        && sets(instruction, Register::RDI)
        && !instruction.is_ip_rel_memory_operand()
        && instruction.memory_index() == Register::None
        && !matches!(instruction.memory_base(), Register::RSP | Register::RBP);

    lea.then(|| usize::try_from(instruction.memory_displacement64()).ok())
        .flatten()
}

fn calls_vtable_entry(instruction: &Instruction) -> Option<usize> {
    let calls = instruction.mnemonic() == Mnemonic::Call
        && instruction.op0_kind() == OpKind::Memory
        && instruction.memory_base() == Register::RDX
        && instruction.memory_index() == Register::None;

    calls
        .then(|| usize::try_from(instruction.memory_displacement64()).ok())
        .flatten()
}

fn wide_immediate(instruction: &Instruction) -> Option<u64> {
    let moves = instruction.mnemonic() == Mnemonic::Mov
        && instruction.op0_kind() == OpKind::Register
        && instruction.op1_kind() == OpKind::Immediate64;

    moves.then(|| instruction.immediate64())
}

fn compares_byte(instruction: &Instruction) -> Option<u8> {
    let compares = instruction.mnemonic() == Mnemonic::Cmp
        && instruction.op0_kind() == OpKind::Memory
        && instruction.memory_size() == iced_x86::MemorySize::UInt8
        && instruction.op1_kind() == OpKind::Immediate8;

    compares.then(|| instruction.immediate8())
}

fn decrements_shared(instruction: &Instruction) -> bool {
    instruction.mnemonic() == Mnemonic::Dec
        && instruction.has_lock_prefix()
        && instruction.op0_kind() == OpKind::Memory
}

fn loads_dword_into(instruction: &Instruction, register: Register) -> Option<usize> {
    let loads = instruction.mnemonic() == Mnemonic::Mov
        && sets(instruction, register)
        && instruction.op1_kind() == OpKind::Memory
        && !instruction.is_ip_rel_memory_operand()
        && instruction.memory_index() == Register::None;

    loads
        .then(|| usize::try_from(instruction.memory_displacement64()).ok())
        .flatten()
}

pub fn handle_load(instructions: &[Instruction], start: usize) -> Option<usize> {
    instructions[start.saturating_sub(HANDLE_LOAD_WITHIN)..start]
        .iter()
        .find_map(|instruction| loads_dword_into(instruction, Register::ESI))
}

fn reader_from(
    instructions: &[Instruction],
    start: usize,
    target: &impl Fn(usize) -> Option<usize>,
) -> Option<Reader> {
    let entities_at = lea_from_register(&instructions[start])?;
    let span = &instructions[start..(start + READER_SPAN).min(instructions.len())];

    let lookup_at = span
        .iter()
        .take(ARGUMENTS_BEFORE_CALL * 2)
        .position(|instruction| slot_call(instruction).is_some())?;
    let lookup = slot_call(&span[lookup_at])?;

    let type_id_call = lookup_at
        + span[lookup_at..]
            .iter()
            .position(|instruction| calls_vtable_entry(instruction).is_some())?;
    let type_id_at = calls_vtable_entry(&span[type_id_call])?;

    let after_type_id = &span[type_id_call..];
    let immediates: Vec<u64> = after_type_id
        .iter()
        .filter_map(wide_immediate)
        .take(2)
        .collect();
    let [low, high] = immediates[..] else {
        return None;
    };

    let mut slot_calls = after_type_id.iter().filter_map(slot_call);

    let text = slot_calls.next()?;
    let as_str = slot_calls.next()?;

    let after_read = &instructions[start + type_id_call..];
    let decrement = after_read.iter().position(decrements_shared)?;

    let shared_tag = after_read[..decrement]
        .iter()
        .rev()
        .find_map(compares_byte)?;
    let drop_slow = after_read[decrement..].iter().find_map(slot_call)?;

    Some(Reader {
        handle_at: handle_load(instructions, start),
        entities_at,
        lookup: target(lookup)?,
        type_id_at,
        type_id: [low, high],
        text: target(text)?,
        as_str: target(as_str)?,
        shared_tag,
        drop_slow: target(drop_slow)?,
    })
}

pub fn pick_reader(
    instructions: &[Instruction],
    target: impl Fn(usize) -> Option<usize>,
) -> Option<Reader> {
    (0..instructions.len())
        .filter(|&index| lea_from_register(&instructions[index]).is_some())
        .find_map(|index| reader_from(instructions, index, &target))
}

fn stores_immediate(instruction: &Instruction) -> Option<u64> {
    let stores = instruction.mnemonic() == Mnemonic::Mov
        && instruction.op0_kind() == OpKind::Memory
        && matches!(
            instruction.op1_kind(),
            OpKind::Immediate32to64 | OpKind::Immediate8to64 | OpKind::Immediate32
        );

    stores.then(|| instruction.immediate(1))
}

pub fn names_type(instructions: &[Instruction], names: &[usize], len: usize) -> bool {
    instructions.iter().enumerate().any(|(index, instruction)| {
        let points_at_name = instruction.mnemonic() == Mnemonic::Lea
            && instruction.is_ip_rel_memory_operand()
            && names.contains(&(instruction.ip_rel_memory_address() as usize));

        points_at_name
            && instructions[index + 1..]
                .iter()
                .take(TYPE_NAME_LEN_WITHIN)
                .any(|next| stores_immediate(next) == Some(len as u64))
    })
}

pub fn creator_type_id(instructions: &[Instruction]) -> Option<usize> {
    instructions
        .iter()
        .take_while(|instruction| instruction.mnemonic() != Mnemonic::Ret)
        .find(|instruction| {
            instruction.mnemonic() == Mnemonic::Movups
                && instruction.op1_kind() == OpKind::Memory
                && instruction.is_ip_rel_memory_operand()
        })
        .map(|instruction| instruction.ip_rel_memory_address() as usize)
}

pub fn creator_calls(
    instructions: &[Instruction],
    target: impl Fn(usize) -> Option<usize>,
) -> Vec<Option<usize>> {
    instructions
        .iter()
        .take_while(|instruction| instruction.mnemonic() != Mnemonic::Ret)
        .filter(|instruction| instruction.mnemonic() == Mnemonic::Call)
        .map(|instruction| match instruction.op0_kind() {
            OpKind::NearBranch64 => Some(instruction.near_branch64() as usize),
            _ => slot_call(instruction).and_then(&target),
        })
        .collect()
}

fn stores_through_rdx(instruction: &Instruction) -> bool {
    instruction.mnemonic() == Mnemonic::Mov
        && instruction.op0_kind() == OpKind::Memory
        && instruction.memory_base() == Register::RDX
        && instruction.memory_displacement64() == 0
}

pub fn state_new_in(instructions: &[Instruction]) -> Option<(usize, usize)> {
    let body: Vec<&Instruction> = instructions
        .iter()
        .take_while(|instruction| instruction.mnemonic() != Mnemonic::Ret)
        .collect();

    let at = (0..body.len()).find(|&index| {
        slot_call(body[index]).is_some()
            && body[index.saturating_sub(CONTEXT_STORE_WITHIN)..index]
                .iter()
                .any(|instruction| stores_through_rdx(instruction))
    })?;
    let follower = body[at + 1..]
        .iter()
        .find_map(|instruction| slot_call(instruction))?;

    Some((slot_call(body[at])?, follower))
}

pub fn follower_takes_text(instructions: &[Instruction], follower_slot: usize) -> bool {
    let Some(at) = instructions
        .iter()
        .position(|instruction| slot_call(instruction) == Some(follower_slot))
    else {
        return false;
    };

    let setup = &instructions[at.saturating_sub(TEXT_ARGUMENT_REACH)..at];

    let points_at_text = setup.iter().any(|instruction| {
        instruction.mnemonic() == Mnemonic::Lea
            && sets(instruction, Register::RDX)
            && instruction.is_ip_rel_memory_operand()
    });
    let gives_length = setup.iter().any(|instruction| {
        instruction.mnemonic() == Mnemonic::Mov
            && sets(instruction, Register::ECX)
            && instruction.op1_kind() == OpKind::Immediate32
    });

    points_at_text && gives_length
}

pub fn pick_follower(followers: &[usize], plain: usize) -> Option<usize> {
    let mut counts: HashMap<usize, usize> = HashMap::new();

    for follower in followers.iter().filter(|follower| **follower != plain) {
        *counts.entry(*follower).or_default() += 1;
    }

    let mut ranked: Vec<(usize, usize)> = counts.into_iter().collect();

    ranked.sort_unstable_by_key(|&(_, count)| std::cmp::Reverse(count));

    match ranked[..] {
        [(only, _)] => Some(only),
        [(first, most), (_, next), ..] if most > next => Some(first),
        _ => None,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TextCreator {
    pub address: usize,
    pub setter: usize,
    pub setter_uses: usize,
    pub calls: usize,
}

pub fn pick_text_creator(creators: &[TextCreator]) -> Option<usize> {
    let most = creators.iter().map(|creator| creator.setter_uses).max()?;

    let mut setters: Vec<usize> = creators
        .iter()
        .filter(|creator| creator.setter_uses == most)
        .map(|creator| creator.setter)
        .collect();

    setters.sort_unstable();
    setters.dedup();

    let [placeholder] = setters[..] else {
        return None;
    };

    creators
        .iter()
        .filter(|creator| creator.setter == placeholder)
        .min_by_key(|creator| (creator.calls, creator.address))
        .map(|creator| creator.address)
}

pub fn pick_creator(candidates: &[(usize, Vec<Option<usize>>)]) -> Option<usize> {
    let mut groups: HashMap<&[Option<usize>], Vec<usize>> = HashMap::new();

    for (address, calls) in candidates {
        groups.entry(calls).or_default().push(*address);
    }

    let largest = groups.values().map(Vec::len).max()?;
    let mut tied = groups.values().filter(|group| group.len() == largest);

    let group = tied.next()?;

    if tied.next().is_some() {
        return None;
    }

    group.iter().min().copied()
}

fn read_usize(image: &MainImage, address: usize) -> Option<usize> {
    let bytes = image.readable(address, size_of::<usize>())?;

    Some(usize::from_le_bytes(bytes.try_into().ok()?))
}

fn type_id_at(image: &MainImage, address: usize) -> Option<[u64; 2]> {
    let bytes = image.readable(address, TYPE_ID_BYTES)?;

    Some([
        u64::from_le_bytes(bytes[..8].try_into().ok()?),
        u64::from_le_bytes(bytes[8..].try_into().ok()?),
    ])
}

struct AnchorSites {
    field: Vec<usize>,
    reader: Vec<usize>,
}

fn rip_target(image: &MainImage, site: usize) -> Option<usize> {
    let lea = decode(image.code(site, SLOT_CALL_LEN + 1)?, site);

    lea.first()
        .filter(|instruction| instruction.is_ip_rel_memory_operand())
        .map(|instruction| instruction.ip_rel_memory_address() as usize)
}

fn anchor_sites(image: &MainImage) -> AnchorSites {
    let field = image.find_data(FIELD_ANCHOR);
    let reader = image.find_data(READER_ANCHOR);

    let every: Vec<usize> = [&field, &reader].into_iter().flatten().copied().collect();
    let sites: Vec<(usize, usize)> = image
        .lea_references(&every)
        .into_iter()
        .filter_map(|site| Some((site, rip_target(image, site)?)))
        .collect();

    let pointing_at = |anchors: &[usize]| -> Vec<usize> {
        sites
            .iter()
            .filter(|(_, target)| anchors.contains(target))
            .map(|(site, _)| *site)
            .collect()
    };

    AnchorSites {
        field: pointing_at(&field),
        reader: pointing_at(&reader),
    }
}

fn resolve_field(image: &MainImage, sites: &[usize]) -> Option<(usize, FieldCalls)> {
    let target = |slot| read_usize(image, slot).filter(|address| image.is_code(*address));

    sites.iter().copied().find_map(|site| {
        let (_, before) = image.code_before(site, SLOT_CALL_LEN)?;
        let builder = target(slot_before(before, site)?)?;
        let after = decode(image.code(site, FIELD_DECODE)?, site);

        Some((builder, pick_field(&after, target)?))
    })
}

fn resolve_reader(image: &MainImage, sites: &[usize]) -> Option<Reader> {
    let target = |slot| read_usize(image, slot).filter(|address| image.is_code(*address));

    sites.iter().copied().find_map(|site| {
        let (from, code) = image.code_before(site, READER_REACH)?;

        (0..READER_SYNC_TRIES)
            .find_map(|skip| pick_reader(&decode(code.get(skip..)?, from + skip), target))
    })
}

pub fn pushes_start(code: &[u8]) -> Option<usize> {
    let mut start = code.len();
    let mut frame = None;

    for _ in 0..MOST_PUSHES {
        match code[..start] {
            [.., REX_B, register] if PUSH.contains(&register) => start -= 2,

            [.., PUSH_RBP] => {
                start -= 1;
                frame = Some(start);
            }

            [.., register] if PUSH.contains(&register) => start -= 1,
            _ => break,
        }
    }

    frame
}

fn resolve_creator(image: &MainImage, type_id: [u64; 2]) -> Option<usize> {
    let pattern = CREATOR_PATTERN.parse::<Pattern>().ok()?;
    let target = |slot| read_usize(image, slot).filter(|address| image.is_code(*address));

    let candidates: Vec<(usize, Vec<Option<usize>>)> = image
        .find_all(&pattern)
        .into_iter()
        .filter_map(|body| {
            let creator = image
                .code_before(body, 2 * MOST_PUSHES)
                .and_then(|(from, code)| Some(from + pushes_start(code)?))?;

            let instructions = decode(image.code(creator, CREATOR_DECODE)?, creator);
            let creates = type_id_at(image, creator_type_id(&instructions)?)? == type_id;

            creates.then(|| (creator, creator_calls(&instructions, target)))
        })
        .collect();

    let mut uses: HashMap<usize, usize> = HashMap::new();

    let text_creators: Vec<TextCreator> = candidates
        .iter()
        .filter_map(|(address, calls)| {
            let instructions = decode(image.code(*address, CREATOR_DECODE)?, *address);
            let (_, follower_slot) = state_new_in(&instructions)?;
            let setter = target(follower_slot)?;

            follower_takes_text(&instructions, follower_slot).then(|| TextCreator {
                address: *address,
                setter,
                setter_uses: *uses
                    .entry(setter)
                    .or_insert_with(|| setter_uses(image, setter)),
                calls: calls.len(),
            })
        })
        .collect();

    match text_creators[..] {
        [] => pick_creator(&candidates),
        _ => pick_text_creator(&text_creators),
    }
}

fn setter_uses(image: &MainImage, setter: usize) -> usize {
    let slots = image.words_within(setter..setter + 1);

    image.call_references(&slots).len()
}

fn first_slot_call_after(image: &MainImage, site: usize) -> Option<usize> {
    decode(image.code(site, FOLLOWER_DECODE)?, site)
        .iter()
        .skip(1)
        .take(FOLLOWER_WITHIN)
        .find_map(slot_call)
}

fn resolve_with_placeholder(image: &MainImage, creator: usize) -> Option<PlaceholderSetter> {
    let target = |slot| read_usize(image, slot).filter(|address| image.is_code(*address));

    let creator_code = decode(image.code(creator, CREATOR_DECODE)?, creator);
    let (new_slot, plain_slot) = state_new_in(&creator_code).part("new slot, plain slot")?;
    let plain = target(plain_slot).part("plain")?;

    if follower_takes_text(&creator_code, plain_slot) {
        return Some(PlaceholderSetter::Text(plain));
    }

    let (from, region) = image
        .code_around(creator, NEIGHBOURHOOD)
        .part("from, region")?;
    let mut sites = Vec::new();

    crate::image::rip_call_slots(region, from, |site, slot| {
        if slot == new_slot {
            sites.push(site);
        }
    });

    let followers: Vec<usize> = sites
        .into_iter()
        .filter_map(|site| target(first_slot_call_after(image, site)?))
        .collect();

    pick_follower(&followers, plain).map(PlaceholderSetter::Message)
}

fn call_target_at(image: &MainImage, at: usize) -> Option<usize> {
    let call = decode(image.code(at, SLOT_CALL_LEN)?, at);

    call.first()
        .and_then(slot_call)
        .and_then(|slot| read_usize(image, slot))
        .filter(|address| image.is_code(*address))
}

fn resolve_plain_new(image: &MainImage, handle_at: usize, clone: usize) -> Option<usize> {
    let pattern = PLAIN_NEW_PATTERN.parse::<Pattern>().ok()?;

    let matching: Vec<usize> = image
        .find_all(&pattern)
        .into_iter()
        .filter(|&new| {
            let offset = image
                .code(new + PLAIN_NEW_OFFSET_AT, size_of::<u32>())
                .and_then(|bytes| bytes.try_into().ok())
                .map(u32::from_le_bytes);

            offset.is_some_and(|offset| offset as usize == handle_at)
                && call_target_at(image, new + PLAIN_NEW_CALL_AT) == Some(clone)
        })
        .collect();

    match matching[..] {
        [only] => Some(only),
        _ => None,
    }
}

fn resolve_plain_child(image: &MainImage) -> Option<usize> {
    let pattern = PLAIN_CHILD_PATTERN.parse::<Pattern>().ok()?;
    let names = image.find_data(PLAIN_TYPE_NAME);

    let mut verdicts: HashMap<usize, bool> = HashMap::new();

    image.find_all(&pattern).into_iter().find(|&child| {
        let Some(into_element) = call_target_at(image, child + PLAIN_CHILD_CALL_AT) else {
            return false;
        };

        *verdicts.entry(into_element).or_insert_with(|| {
            image
                .code(into_element, INTO_ELEMENT_DECODE)
                .is_some_and(|code| {
                    names_type(&decode(code, into_element), &names, PLAIN_TYPE_NAME.len())
                })
        })
    })
}

fn resolve_plain(image: &MainImage, reader: &Reader, search_builder: usize) -> Option<PlainField> {
    let clone = decode(
        image.code(search_builder, CLONE_CALL_DECODE)?,
        search_builder,
    )
    .iter()
    .find_map(slot_call)
    .and_then(|slot| read_usize(image, slot))?;

    Some(PlainField {
        new: resolve_plain_new(image, reader.handle_at?, clone)?,
        child: resolve_plain_child(image)?,
    })
}

pub fn resolve(image: &MainImage) -> Option<TextFieldKit> {
    let sites = anchor_sites(image);

    let (builder, calls) = resolve_field(image, &sites.field).part("builder, calls")?;
    let reader = resolve_reader(image, &sites.reader).part("reader")?;

    let create = resolve_creator(image, reader.type_id).part("create")?;

    let search = SearchField {
        builder,
        with_id: calls.with_id,
        flag_at: calls.flag_at,
        child: calls.child,
    };
    let field =
        resolve_plain(image, &reader, builder).map_or(FieldKind::Search(search), FieldKind::Plain);

    Some(TextFieldKit {
        create,
        field,
        element: calls.element,
        with_placeholder: resolve_with_placeholder(image, create),
        reader,
    })
}

fn function<T: Copy>(address: usize) -> T {
    assert_eq!(size_of::<T>(), size_of::<usize>());

    unsafe { std::mem::transmute_copy(&address) }
}

pub fn create(kit: &TextFieldKit, app: *mut c_void, window: *mut c_void) -> Handle {
    let mut handle = Handle::default();

    function::<Create>(kit.create)(&mut handle, app, window);

    handle
}

impl Handle {
    fn entity(&self) -> (u32, u32) {
        let id = self.0[0];

        (id as u32, (id >> 32) as u32)
    }
}

fn state(reader: &Reader, app: *mut c_void, handle: &Handle) -> Option<usize> {
    let (low, high) = handle.entity();
    let entities = unsafe { app.cast::<u8>().add(reader.entities_at) }.cast::<c_void>();

    let Pair(state, vtable) = function::<Lookup>(reader.lookup)(entities, low, high);

    if state == 0 || vtable == 0 {
        return None;
    }

    let type_id_of = unsafe { *((vtable + reader.type_id_at) as *const usize) };
    let mut found = [0u64; 2];

    function::<TypeIdOf>(type_id_of)(&mut found, state);

    (found == reader.type_id).then_some(state)
}

fn set_placeholder(
    kit: &TextFieldKit,
    app: *mut c_void,
    handle: &Handle,
    placeholder: Placeholder,
) {
    let Some(setter) = kit.with_placeholder else {
        return;
    };
    let Some(state) = state(&kit.reader, app, handle) else {
        return;
    };

    let mut moved_copy = Box::new(StateCopy([0; STATE_COPY_BYTES]));

    match setter {
        PlaceholderSetter::Message(with_placeholder) => {
            let message = Message {
                key: placeholder.key.as_ptr(),
                key_len: placeholder.key.len(),
                default: placeholder.text.as_ptr(),
                default_len: placeholder.text.len(),
                hash: message_hash(placeholder.key),
            };

            function::<WithPlaceholder>(with_placeholder)(&mut *moved_copy, state, &message);
        }

        PlaceholderSetter::Text(with_placeholder) => {
            function::<WithPlaceholderText>(with_placeholder)(
                &mut *moved_copy,
                state,
                placeholder.text.as_ptr(),
                placeholder.text.len(),
            );
        }
    }

    std::mem::forget(moved_copy);
}

pub fn read(reader: &Reader, app: *mut c_void, handle: &Handle) -> Option<String> {
    let state = state(reader, app, handle)?;

    let mut shared = SharedText([0; SHARED_TEXT_WORDS]);

    function::<ReadText>(reader.text)(&mut shared, state);

    let Pair(pointer, len) = function::<AsStr>(reader.as_str)(&shared);

    let bytes = unsafe { std::slice::from_raw_parts(pointer as *const u8, len) };
    let text = String::from_utf8_lossy(bytes).into_owned();

    release(reader, &mut shared);

    Some(text)
}

fn release(reader: &Reader, shared: &mut SharedText) {
    let tag = shared.0[0] as u8;

    if tag < reader.shared_tag {
        return;
    }

    let count = unsafe { &*(shared.0[1] as *const AtomicUsize) };

    if count.fetch_sub(1, Ordering::Release) == 1 {
        fence(Ordering::Acquire);
        function::<DropSlow>(reader.drop_slow)(&mut shared.0[1]);
    }
}

pub fn field(
    kit: &TextFieldKit,
    plugin: &str,
    key: &str,
    placeholder: Placeholder,
    app: *mut c_void,
    window: *mut c_void,
) -> Handle {
    let mut fields = FIELDS.lock();

    let fields = fields.get_or_insert_with(HashMap::new);
    let name = field_name(plugin, key);

    if let Some(known) = fields.get(&name)
        && known.window == window as usize
    {
        return known.handle;
    }

    let handle = create(kit, app, window);

    set_placeholder(kit, app, &handle, placeholder);

    fields.insert(
        name,
        Field {
            handle,
            window: window as usize,
            seen: String::new(),
        },
    );

    handle
}

pub fn observe(plugin: &str, key: &str, text: String, save: Save) {
    let changed = {
        let mut fields = FIELDS.lock();

        match fields
            .as_mut()
            .and_then(|fields| fields.get_mut(&field_name(plugin, key)))
        {
            Some(field) if field.seen != text => {
                field.seen.clone_from(&text);
                true
            }

            _ => false,
        }
    };

    if !changed {
        return;
    }

    remember(
        &mut TYPED.lock(),
        Typed {
            plugin: plugin.to_owned(),
            key: key.to_owned(),
            text,
            at: Instant::now(),
        },
    );

    SAVER.call_once(|| {
        let spawned = thread::Builder::new()
            .name(SAVER_THREAD.to_owned())
            .spawn(move || save_settled(save));

        if let Err(error) = spawned {
            tracing::warn!(%error, "starting the text setting saver failed");
        }
    });
}

fn field_name(plugin: &str, key: &str) -> (String, String) {
    (plugin.to_owned(), key.to_owned())
}

pub fn forget(plugin: &str, key: &str) {
    let name = field_name(plugin, key);

    if let Some(fields) = FIELDS.lock().as_mut() {
        fields.remove(&name);
    }

    TYPED
        .lock()
        .retain(|typed| typed.plugin != plugin || typed.key != key);
}

fn forget_saved(
    fields: &mut HashMap<(String, String), Field>,
    name: &(String, String),
    saved: &str,
) {
    if fields.get(name).is_some_and(|field| field.seen == saved) {
        fields.remove(name);
    }
}

fn renew_saved(plugin: &str, key: &str, saved: &str) {
    if let Some(fields) = FIELDS.lock().as_mut() {
        forget_saved(fields, &field_name(plugin, key), saved);
    }
}

pub fn remember(typed: &mut Vec<Typed>, latest: Typed) {
    typed.retain(|known| known.plugin != latest.plugin || known.key != latest.key);
    typed.push(latest);
}

pub fn settled(typed: &mut Vec<Typed>, now: Instant) -> Vec<Typed> {
    let (ready, waiting) = typed
        .drain(..)
        .partition(|known| now.saturating_duration_since(known.at) >= SAVE_AFTER);

    *typed = waiting;

    ready
}

fn save_settled(save: Save) {
    loop {
        thread::sleep(SAVER_TICK);

        let ready = settled(&mut TYPED.lock(), Instant::now());

        for typed in ready {
            save(&typed.plugin, &typed.key, typed.text.clone());
            renew_saved(&typed.plugin, &typed.key, &typed.text);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SIDEBAR_AT: usize = 0xac94011;
    const SIDEBAR: &str = "ff 15 79 a1 c6 0d 48 8d 15 b6 c1 ca f6 48 8d bc 24 c0 12 00 00 48 8d \
         b4 24 00 0a 00 00 6a 14 59 ff 15 61 a1 c6 0d 48 8d b4 24 c0 12 00 00 c6 86 e4 00 00 00 \
         01 48 8d bc 24 00 0a 00 00 b9 f0 00 00 00 f3 a4 48 8b 7c 24 28 ff 15 88 28 c6 0d 48 89 \
         c7 ff 15 0f a6 c5 0d 48 8b 10 f0 48 ff 02 0f 8e 18 26 00 00 48 8d bc 24 c0 12 00 00 48 \
         8d b4 24 00 0a 00 00 ff 15 6c c1 c5 0d 48 8d bc 24 00 0a 00 00 4c 8d a4 24 00 11 00 00 \
         48 8d 94 24 c0 12 00 00 4c 89 e6 ff 15 f3 a0 c6 0d 48 8d bc 24 c0 12 00 00 48 8d b4 24 \
         00 0a 00 00 ff 15 0d a6 c5 0d";

    const READER_AT: usize = 0x12e2823c;
    const READER: &str = "48 89 f0 8b b6 98 02 00 00 8b 90 9c 02 00 00 48 8d 79 28 41 b5 01 40 b5 01 41 b7 01 b3 01 ff 15 10 69 ac 05 49 89 \
         c6 48 85 c0 0f 84 f3 1f 00 00 41 b5 01 48 8d bc 24 10 02 00 00 40 b5 01 41 b7 01 b3 01 \
         4c 89 f6 ff 52 18 48 8b 84 24 10 02 00 00 48 b9 32 ac fe d4 22 7f 23 06 48 31 c8 48 8b \
         8c 24 18 02 00 00 48 ba bd f5 2a 7a 32 8b 86 3d 48 31 d1 48 09 c1 0f 85 a7 1f 00 00 41 \
         b5 01 48 8d bc 24 10 02 00 00 40 b5 01 41 b7 01 b3 01 4c 89 f6 ff 15 7c ff ac 05 48 8d \
         bc 24 10 02 00 00 ff 15 96 f9 ac 05 49 89 c6 49 89 d7 49 01 c7 48 8b 1d d6 39 d2 05 4d \
         39 fe 74 10 41 0f b6 3e 49 ff c6 ff d3 eb f0 41 b6 02 80 bc 24 10 02 00 00 19 73 19 45 \
         31 f6 80 bc 24 10 02 00 00 19 72 27 48 8b 84 24 18 02 00 00 f0 48 ff 08 75 19 48 8d bc \
         24 18 02 00 00 41 b5 01 40 b5 01 41 b7 01 b3 01 ff 15 1d 4e c6 05";

    const CREATOR: &str = "55 41 57 41 56 41 54 53 48 81 ec 70 02 00 00 49 89 d4 48 89 f3 49 89 \
         fe 48 ff 86 e0 05 00 00 4c 8d 7e 28 48 89 e7 4c 89 fe ff 15 96 52 d3 0d 48 8d 7c 24 78 \
         48 89 e6 ff 15 30 82 d2 0d 0f 10 44 24 78 0f 10 8c 24 88 00 00 00 0f 29 4c 24 30 0f 29 \
         44 24 20 40 b5 01 8b 14 24 8b 4c 24 04 48 8d 7c 24 60 4c 89 fe ff 15 61 52 d3 0d 48 8d \
         bc 24 88 01 00 00 48 89 e6 ff 15 98 82 d2 0d 48 8d bc 24 88 01 00 00 0f 10 07 0f 10 4f \
         10 48 8d 54 24 78 0f 11 4a 18 0f 11 42 08 48 89 1a 4c 89 e6 ff 15 30 52 d3 0d 40 b5 01 \
         48 8d bc 24 88 00 00 00 41 b4 01 ff 15 ac 81 d2 0d c3";

    const PLAIN_NEW: &str =
        "53 48 89 fb 48 81 c7 98 02 00 00 ff 15 2f 91 e7 05 c7 83 f8 00 00 00 00";

    const PLAIN_CHILD_AT: usize = 0x10fb7753;
    const PLAIN_CHILD: &str = "41 56 53 48 83 ec 48 48 89 f3 49 89 fe 48 8d 05 d1 e1 f6 06 48 89 \
         e7 48 89 d6 48 89 c2 ff 15 da 03 94 07";

    const INTO_ELEMENT_AT: usize = 0x12e9bcf0;
    const INTO_ELEMENT: &str = "53 48 81 ec 70 06 00 00 48 89 fb 48 8d 7c 24 10 ba 10 03 00 00 \
         ff 15 7d 27 a5 05 c7 84 24 50 06 00 00 00 00 00 00 48 c7 84 24 20 03 00 00 02 00 00 00 0f \
         57 c0 0f 11 84 24 58 06 00 00 48 c7 04 24 00 00 00 00 c6 84 24 68 06 00 00 00 48 c7 84 24 \
         a0 05 00 00 02 00 00 00 48 8d 05 69 a8 72 f2 48 89 84 24 40 06 00 00 48 c7 84 24 48 06 00 \
         00 26 00 00 00 48 89 e6 48 89 df ff 15 e0 ba ca 05";

    fn bytes(text: &str) -> Vec<u8> {
        text.split_whitespace()
            .map(|byte| u8::from_str_radix(byte, 16).unwrap())
            .collect()
    }

    fn slot_target(slot: usize) -> Option<usize> {
        Some(slot + 0x1000)
    }

    #[test]
    fn the_field_calls_follow_the_search_id() {
        let code = bytes(SIDEBAR);
        let site = SIDEBAR_AT + SLOT_CALL_LEN;

        let builder = slot_before(&code[..SLOT_CALL_LEN], site);
        let field = pick_field(&decode(&code[SLOT_CALL_LEN..], site), slot_target).unwrap();

        assert_eq!(builder, Some(0x188fe190));
        assert_eq!(field.with_id, 0x188fe198 + 0x1000);
        assert_eq!(field.flag_at, 0xe4);
        assert_eq!(field.child, 0x188fe1a0 + 0x1000);
        assert_eq!(field.element, 0x188ee6d0 + 0x1000);
    }

    #[test]
    fn only_a_call_ending_at_the_site_is_the_builder() {
        let code = bytes(SIDEBAR);

        let register_call = bytes("48 89 c7 ff d3 90");

        assert_eq!(
            slot_before(&code[1..SLOT_CALL_LEN + 1], SIDEBAR_AT + 7),
            None
        );
        assert_eq!(slot_before(&register_call, SIDEBAR_AT), None);
    }

    #[test]
    fn the_reader_gives_lookup_type_text_and_release() {
        let code = bytes(READER);

        let reader = pick_reader(&decode(&code, READER_AT), slot_target).unwrap();
        let drop_slot = READER_AT + code.len() + 0x05c64e1d;

        assert_eq!(reader.handle_at, Some(0x298));
        assert_eq!(reader.entities_at, 0x28);
        assert_eq!(reader.lookup, 0x188eeb70 + 0x1000);
        assert_eq!(reader.type_id_at, 0x18);
        assert_eq!(reader.type_id, [0x06237f22d4feac32, 0x3d868b327a2af5bd]);
        assert_eq!(reader.text, 0x188f8250 + 0x1000);
        assert_eq!(reader.as_str, 0x188f7c78 + 0x1000);
        assert_eq!(reader.shared_tag, 0x19);
        assert_eq!(reader.drop_slow, drop_slot + 0x1000);
    }

    #[test]
    fn a_reader_without_its_type_check_is_refused() {
        let code = bytes(READER);
        let cut = 15 + 56;

        assert!(pick_reader(&decode(&code[..cut], READER_AT), slot_target).is_none());
    }

    #[test]
    fn the_creator_is_the_one_of_the_largest_identical_group() {
        let plain = vec![Some(1), Some(2), Some(3)];
        let placeholder = vec![Some(1), Some(2), Some(4)];

        let candidates = vec![
            (0x30, plain.clone()),
            (0x10, placeholder.clone()),
            (0x20, plain.clone()),
            (0x40, plain),
        ];
        let tied = vec![(0x10, placeholder), (0x20, vec![Some(1)])];

        assert_eq!(pick_creator(&candidates), Some(0x20));
        assert_eq!(pick_creator(&tied), None);
        assert_eq!(pick_creator(&[]), None);
    }

    #[test]
    fn a_creator_starts_at_the_push_of_rbp_before_its_other_pushes() {
        let prologue = [
            0x90, 0x55, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x53,
        ];
        let frameless = [0x90, 0x41, 0x57, 0x53];

        assert_eq!(pushes_start(&prologue), Some(1));
        assert_eq!(pushes_start(&frameless), None);
    }

    #[test]
    fn a_follower_taking_a_static_text_gets_its_pointer_and_length() {
        let code = [
            0x48, 0x8d, 0x15, 0x00, 0x10, 0x00, 0x00, 0x48, 0x8d, 0xbc, 0x24, 0x70, 0x01, 0x00,
            0x00, 0xb9, 0x06, 0x00, 0x00, 0x00, 0xff, 0x15, 0x00, 0x01, 0x00, 0x00,
        ];
        let message = [
            0x48, 0x8d, 0x54, 0x24, 0x20, 0x48, 0x8d, 0xbc, 0x24, 0x70, 0x01, 0x00, 0x00, 0xff,
            0x15, 0x00, 0x01, 0x00, 0x00,
        ];

        assert!(follower_takes_text(&decode(&code, 0x1000), 0x111a));
        assert!(!follower_takes_text(&decode(&code, 0x1000), 0x2222));
        assert!(!follower_takes_text(&decode(&message, 0x1000), 0x1113));
    }

    #[test]
    fn the_text_creator_sets_only_the_most_used_setter() {
        let creator = |address, setter, setter_uses, calls| TextCreator {
            address,
            setter,
            setter_uses,
            calls,
        };

        let playground = [
            creator(0x50, 0x900, 13, 12),
            creator(0x40, 0x800, 89, 13),
            creator(0x30, 0x800, 89, 12),
            creator(0x20, 0x900, 13, 12),
        ];
        let tied = [creator(0x10, 0x800, 5, 12), creator(0x20, 0x900, 5, 12)];

        assert_eq!(pick_text_creator(&playground), Some(0x30));
        assert_eq!(pick_text_creator(&tied), None);
        assert_eq!(pick_text_creator(&[]), None);
    }

    #[test]
    fn typing_is_saved_a_second_after_the_last_change() {
        let start = Instant::now();
        let typed = |key: &str, text: &str, after: u64| Typed {
            plugin: "message-logger".into(),
            key: key.into(),
            text: text.into(),
            at: start + Duration::from_millis(after),
        };

        let mut waiting = Vec::new();

        remember(&mut waiting, typed("marker", "a", 0));
        remember(&mut waiting, typed("other", "x", 100));
        remember(&mut waiting, typed("marker", "ab", 600));

        let early = settled(&mut waiting, start + Duration::from_millis(1100));
        let late = settled(&mut waiting, start + Duration::from_millis(1600));

        assert_eq!(early, [typed("other", "x", 100)]);
        assert_eq!(late, [typed("marker", "ab", 600)]);
        assert!(waiting.is_empty());
    }

    #[test]
    fn the_state_is_made_by_the_call_after_the_context_is_stored() {
        let at = 0xabc58d3;
        let code = bytes(CREATOR);

        let found = state_new_in(&decode(&code, at));

        assert_eq!(found, Some((0x188faba8, 0x188edb38)));
    }

    #[test]
    fn the_placeholder_setter_is_the_most_common_other_follower() {
        let plain = 0x10;

        assert_eq!(
            pick_follower(&[0x10, 0x20, 0x20, 0x30, 0x10], plain),
            Some(0x20)
        );
        assert_eq!(pick_follower(&[0x10, 0x20, 0x30], plain), None);
        assert_eq!(pick_follower(&[0x10, 0x10], plain), None);
        assert_eq!(pick_follower(&[0x40], plain), Some(0x40));
    }

    #[test]
    fn the_patterns_parse() {
        assert!(CREATOR_PATTERN.parse::<Pattern>().is_ok());
        assert!(PLAIN_NEW_PATTERN.parse::<Pattern>().is_ok());
        assert!(PLAIN_CHILD_PATTERN.parse::<Pattern>().is_ok());
    }

    #[test]
    fn the_plain_builder_and_its_child_match_their_patterns() {
        let new = bytes(PLAIN_NEW);
        let child = bytes(PLAIN_CHILD);

        let new_pattern = PLAIN_NEW_PATTERN.parse::<Pattern>().unwrap();
        let child_pattern = PLAIN_CHILD_PATTERN.parse::<Pattern>().unwrap();

        assert_eq!(new_pattern.find_all(&new), [0]);
        assert_eq!(child_pattern.find_all(&child), [0]);
        assert_eq!(
            &new[PLAIN_NEW_OFFSET_AT..PLAIN_NEW_CALL_AT],
            [0x98, 0x02, 0, 0]
        );
        assert!(
            slot_call(
                &decode(
                    &child[PLAIN_CHILD_CALL_AT..],
                    PLAIN_CHILD_AT + PLAIN_CHILD_CALL_AT
                )[0]
            )
            .is_some()
        );
    }

    #[test]
    fn the_text_input_element_is_named_with_its_length() {
        let code = bytes(INTO_ELEMENT);
        let name = 0x55c65b9;

        let instructions = decode(&code, INTO_ELEMENT_AT);

        assert!(names_type(&instructions, &[name], PLAIN_TYPE_NAME.len()));
        assert!(!names_type(
            &instructions,
            &[name],
            PLAIN_TYPE_NAME.len() + 1
        ));
        assert!(!names_type(
            &instructions,
            &[name + 1],
            PLAIN_TYPE_NAME.len()
        ));
    }

    #[test]
    fn a_saved_field_is_renewed_unless_typing_went_on() {
        let field = |seen: &str| Field {
            handle: Handle::default(),
            window: 0,
            seen: seen.into(),
        };
        let name = field_name("message-logger", "marker");

        let mut fields = HashMap::from([(name.clone(), field("ab"))]);

        forget_saved(&mut fields, &name, "a");

        assert!(fields.contains_key(&name));

        forget_saved(&mut fields, &name, "ab");

        assert!(!fields.contains_key(&name));
    }
}
