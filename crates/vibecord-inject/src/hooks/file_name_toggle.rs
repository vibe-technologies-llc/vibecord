use std::{
    cell::Cell,
    ffi::c_void,
    ops::Range,
    panic::{AssertUnwindSafe, catch_unwind},
    sync::OnceLock,
    time::Duration,
};

use iced_x86::{Instruction, Mnemonic, OpKind, Register};
use parking_lot::Mutex;
use serde_json::{Value, json};
use vibecord_control::{Request, Response, known::anonymise_file_names};

use super::{
    asm::{self, decode, decode_up_to, gpr, is_slot_call, only, slot_call, until_return},
    control_feed::{Feed, Pace, fire, redraw},
    ffi::{ClickVtable, Original, SCRATCH_BYTES, ScopedCell, Scratch, function},
    kits::{KitId, Kits},
    plugin_switches,
    settings_icon::{icon_index, icon_names},
    settings_view::{self, MessageDefault, message_hash, static_default},
};
use crate::{
    hook::{HookError, InlineHook},
    image::{Located, MainImage},
    parts::Part,
    registry::{Found, Hook, HookName, Need},
    scan::Pattern,
};

const FILENAME_KEY: &[u8] = b"filename";
const FILE_SIZE_KEY: &[u8] = b"file_size";
const TILE_MEDIA: &[u8] = b"tile-media";
const TILE_REMOVE: &[u8] = b"tile-remove";
const SERIALIZER_BACK: usize = 0x100;
const SERIALIZER_AHEAD: usize = 0x80;
const SIZE_READ_WITHIN: usize = 8;
const KEY_LENGTH_WITHIN: usize = 8;
const KEY_WORD: usize = 8;
const IMMEDIATE_OPERAND_AT: usize = 2;
const READER_DECODE: usize = 0x80;
const COPY_ARGUMENTS_WITHIN: usize = 3;
const TILE_PROLOGUE: &str = "55 41 57 41 56 41 55 41 54 53 48 81 ec ? ? 00 00";
const TILE_REACH: usize = 0x1000;
const FUNCTION_DECODE: usize = 0x2000;
const WRAPPER_DECODE: usize = 0x400;
const PACKED_MEDIA_HOPS: usize = 3;
const ACTIONS_REACH: usize = 0x1000;
const ID_STORES_BACK: usize = 0x20;
const REMOVE_DECODE: usize = 0x200;
const ARGUMENT_COPY_WITHIN: usize = 16;
const HASH_BEFORE_CALL: usize = 2;
const TEXT_OUT_WITHIN: usize = 4;
const LABEL_COPY_WITHIN: usize = 4;
const STACK_ARGUMENTS: u64 = 2;
const WORD: u64 = 8;
const SHAPE_DECODE: usize = 0x100;
const COUNT_SET_WITHIN: usize = 4;
const BOX_ARGUMENTS_WITHIN: usize = 2;
const LEAST_CHILD_COPIES: usize = 2;
const ID_BYTES: usize = 0x28;
const LABEL_WORDS: usize = 3;
const LABEL_LAST_WORD: usize = LABEL_WORDS - 1;
const REMOVE_ICON: &str = "Trash";
const ANONYMISED_ICON: &str = "TextLock";
const OWN_NAME_ICON: &str = "Text";
const KEEP_KEY: &str = "VIBECORD_FILE_NAME_KEEP";
const KEEP_TEXT: &str = "Keep File Name";
const ANONYMISE_KEY: &str = "VIBECORD_FILE_NAME_ANONYMISE";
const ANONYMISE_TEXT: &str = "Anonymise File Name";
const LONGEST_NAME: usize = 4096;
const FILES_KEPT: usize = 4096;
const PACE: Pace = Pace {
    fresh_for: Duration::from_secs(1),
    retry_after: Duration::from_secs(1),
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UploadLayout {
    pub name: usize,
    pub name_ptr: usize,
    pub name_len: usize,
    pub size: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SerializerFields {
    pub name: usize,
    pub size: usize,
    pub reader_call: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IdLayout {
    pub name_at: usize,
    pub len_at: usize,
    pub tags: Vec<(usize, u8)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RemoveCalls {
    pub translate: usize,
    pub on_click: usize,
    pub child: usize,
    pub child_site: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ButtonLayout {
    pub label: usize,
    pub handler: usize,
    pub icon: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Chain {
    actions: usize,
    remove_site: usize,
}

#[derive(Clone, Debug)]
pub struct Kit {
    tile: usize,
    layout: UploadLayout,
    id: IdLayout,
    calls: RemoveCalls,
    button: ButtonLayout,
    anonymised_icon: u16,
    own_name_icon: u16,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct FileKey {
    filename: String,
    file_size: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Marked {
    file: FileKey,
    anonymise: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Marks {
    by_default: Option<bool>,
    files: Vec<Marked>,
}

type TileFn =
    extern "C-unwind" fn(*mut u8, *const u8, usize, usize, usize, usize, usize, usize) -> *mut u8;
type ChildFn = extern "C-unwind" fn(*mut u8, *mut u8, *mut u8) -> *mut u8;
type OnClickFn =
    extern "C-unwind" fn(*mut u8, *mut u8, *const FileKey, *const ClickVtable<FileKey>) -> *mut u8;
type Translate =
    extern "C-unwind" fn(*mut usize, *const u8, usize, u64, *const MessageDefault) -> *mut u8;

static CLICK_VTABLE: ClickVtable<FileKey> = ClickVtable::zero_sized(clicked);
static ID_NAME: &str = "vibecord-file-name";
static KIT: OnceLock<Kit> = OnceLock::new();
static TILE_ORIGINAL: Original<TileFn> = Original::new();
static CHILD_ORIGINAL: Original<ChildFn> = Original::new();
static MARKS: Feed<Marks> = Feed::new("file names", PACE, marks_question, answered_marks);
static FILES: Mutex<Vec<&'static FileKey>> = Mutex::new(Vec::new());

thread_local! {
    static CURRENT_TILE: Cell<usize> = const { Cell::new(0) };
}

fn rip_lea_target(instruction: &Instruction) -> Option<usize> {
    (instruction.mnemonic() == Mnemonic::Lea && instruction.is_ip_rel_memory_operand())
        .then(|| instruction.ip_rel_memory_address() as usize)
}

fn has_memory_operand(instruction: &Instruction) -> bool {
    (0..instruction.op_count()).any(|operand| instruction.op_kind(operand) == OpKind::Memory)
}

fn reads_field(instruction: &Instruction, base: Register) -> Option<usize> {
    (instruction.mnemonic() == Mnemonic::Mov
        && instruction.op0_kind() == OpKind::Register
        && instruction.op0_register().is_gpr64()
        && instruction.op1_kind() == OpKind::Memory
        && instruction.memory_base() == base
        && instruction.memory_index() == Register::None)
        .then(|| instruction.memory_displacement64() as usize)
}

fn is_callee_saved(register: Register) -> bool {
    matches!(
        register,
        Register::RBX
            | Register::RBP
            | Register::R12
            | Register::R13
            | Register::R14
            | Register::R15
    )
}

fn writes_register(instruction: &Instruction, register: Register) -> bool {
    instruction.op_count() > 0
        && instruction.op0_kind() == OpKind::Register
        && gpr(instruction.op0_register()).is_some_and(|written| gpr(register) == Some(written))
        && !matches!(
            instruction.mnemonic(),
            Mnemonic::Cmp | Mnemonic::Test | Mnemonic::Push
        )
}

fn moved_from(instruction: &Instruction, into: Register) -> Option<Register> {
    (instruction.mnemonic() == Mnemonic::Mov
        && instruction.op0_kind() == OpKind::Register
        && instruction.op0_register() == into
        && instruction.op1_kind() == OpKind::Register)
        .then(|| instruction.op1_register())
}

pub fn string_fields(reader: &[Instruction]) -> Option<(usize, usize)> {
    let source_kept = reader
        .iter()
        .position(|instruction| writes_register(instruction, Register::RSI))
        .unwrap_or(reader.len());
    let loads: Vec<(Register, usize)> = reader[..source_kept]
        .iter()
        .filter(|instruction| is_callee_saved(instruction.op0_register()))
        .filter_map(|instruction| {
            Some((
                instruction.op0_register(),
                reads_field(instruction, Register::RSI)?,
            ))
        })
        .collect();
    let field_in = |register: Register| {
        loads
            .iter()
            .find(|(loaded, _)| *loaded == register)
            .map(|&(_, field)| field)
    };

    reader
        .iter()
        .enumerate()
        .filter(|(_, instruction)| is_slot_call(instruction))
        .find_map(|(at, _)| {
            let arguments = &reader[at.saturating_sub(COPY_ARGUMENTS_WITHIN)..at];
            let pointer = arguments
                .iter()
                .find_map(|instruction| moved_from(instruction, Register::RSI))?;
            let length = arguments
                .iter()
                .find_map(|instruction| moved_from(instruction, Register::RDX))?;

            let fields = (field_in(pointer)?, field_in(length)?);

            (fields.0 != fields.1).then_some(fields)
        })
}

fn immediate_word(instruction: &Instruction) -> Option<u64> {
    (instruction.mnemonic() == Mnemonic::Mov
        && instruction.op0_kind() == OpKind::Register
        && instruction.op1_kind() == OpKind::Immediate64)
        .then(|| instruction.immediate64())
}

fn stores_length(instruction: &Instruction, length: usize) -> bool {
    instruction.mnemonic() == Mnemonic::Mov
        && instruction.op0_kind() == OpKind::Memory
        && matches!(
            instruction.op1_kind(),
            OpKind::Immediate32to64 | OpKind::Immediate32
        )
        && instruction.immediate(1) == length as u64
}

fn key_at(
    code: &[Instruction],
    at: usize,
    key: &[u8],
    names: &impl Fn(usize, &[u8]) -> bool,
) -> bool {
    let Some(instruction) = code.get(at) else {
        return false;
    };

    if let Some(target) = rip_lea_target(instruction) {
        return names(target, key);
    }

    let built_inline = immediate_word(instruction)
        .is_some_and(|word| key.len() >= KEY_WORD && key.starts_with(&word.to_le_bytes()));

    built_inline
        && code[at + 1..]
            .iter()
            .take(KEY_LENGTH_WITHIN)
            .any(|following| stores_length(following, key.len()))
}

fn item_field(instruction: &Instruction) -> Option<(Register, usize)> {
    let field = match instruction.mnemonic() {
        Mnemonic::Mov
            if instruction.op0_kind() == OpKind::Register
                && instruction.op0_register().is_gpr64()
                && instruction.op1_kind() == OpKind::Memory
                && instruction.memory_index() == Register::None =>
        {
            (
                instruction.memory_base(),
                instruction.memory_displacement64() as usize,
            )
        }

        Mnemonic::Add
            if instruction.op0_kind() == OpKind::Register
                && instruction.op0_register().is_gpr64()
                && matches!(
                    instruction.op1_kind(),
                    OpKind::Immediate32to64 | OpKind::Immediate8to64
                ) =>
        {
            (
                instruction.op0_register(),
                instruction.immediate(1) as usize,
            )
        }

        _ => return None,
    };

    is_callee_saved(field.0).then_some(field)
}

fn is_name_lea(instruction: &Instruction, base: Register) -> bool {
    instruction.mnemonic() == Mnemonic::Lea
        && instruction.op0_register() == Register::RSI
        && !instruction.is_ip_rel_memory_operand()
        && instruction.memory_base() == base
        && instruction.memory_index() == Register::None
}

pub fn upload_fields(
    before: &[Instruction],
    after: &[Instruction],
    names: impl Fn(usize, &[u8]) -> bool,
) -> Option<SerializerFields> {
    if !key_at(after, 0, FILE_SIZE_KEY, &names) {
        return None;
    }

    let (base, size) = after
        .iter()
        .skip(1)
        .take(SIZE_READ_WITHIN)
        .find_map(item_field)?;

    let named_at = (0..before.len())
        .rev()
        .find(|&at| key_at(before, at, FILENAME_KEY, &names))?;
    let following = &before[named_at + 1..];
    let name_lea_at = following
        .iter()
        .position(|instruction| is_name_lea(instruction, base))?;

    let reader = following[name_lea_at + 1..]
        .iter()
        .find(|instruction| is_slot_call(instruction))?;

    Some(SerializerFields {
        name: following[name_lea_at].memory_displacement64() as usize,
        size,
        reader_call: reader.ip() as usize,
    })
}

fn frame_size(body: &[Instruction]) -> Option<u64> {
    let pushes = body
        .iter()
        .take_while(|instruction| instruction.mnemonic() == Mnemonic::Push)
        .count();
    let sub = body.get(pushes)?;

    (sub.mnemonic() == Mnemonic::Sub
        && sub.op0_register() == Register::RSP
        && matches!(
            sub.op1_kind(),
            OpKind::Immediate32to64 | OpKind::Immediate8to64
        ))
    .then(|| pushes as u64 * WORD + sub.immediate(1))
}

fn stack_arguments_read(body: &[Instruction], frame: u64) -> u64 {
    let first_argument = frame + WORD;

    body.iter()
        .filter(|instruction| {
            has_memory_operand(instruction)
                && instruction.memory_base() == Register::RSP
                && instruction.memory_index() == Register::None
        })
        .map(|instruction| instruction.memory_displacement64())
        .filter(|&displacement| displacement >= first_argument)
        .map(|displacement| (displacement - first_argument) / WORD + 1)
        .max()
        .unwrap_or(0)
}

pub fn reads_upload(body: &[Instruction], layout: &UploadLayout) -> bool {
    let Some(frame) = frame_size(body) else {
        return false;
    };

    if stack_arguments_read(body, frame) > STACK_ARGUMENTS {
        return false;
    }

    let Some(copy_at) = body
        .iter()
        .take(ARGUMENT_COPY_WITHIN)
        .position(|instruction| {
            instruction.mnemonic() == Mnemonic::Mov
                && instruction.op0_kind() == OpKind::Register
                && instruction.op1_kind() == OpKind::Register
                && instruction.op1_register() == Register::RSI
                && is_callee_saved(instruction.op0_register())
        })
    else {
        return false;
    };
    let item = body[copy_at].op0_register();
    let wanted = [layout.name + layout.name_ptr, layout.name + layout.name_len];

    let unchanged = body[copy_at + 1..]
        .iter()
        .take_while(|instruction| !writes_register(instruction, item));
    let read: Vec<usize> = unchanged
        .filter_map(|instruction| reads_field(instruction, item))
        .collect();

    wanted.iter().all(|field| read.contains(field))
}

fn stores_register_field(
    instruction: &Instruction,
    value: Register,
    offset: usize,
) -> Option<Register> {
    (instruction.mnemonic() == Mnemonic::Mov
        && instruction.op0_kind() == OpKind::Memory
        && instruction.memory_index() == Register::None
        && instruction.memory_displacement64() as usize == offset
        && instruction.op1_kind() == OpKind::Register
        && instruction.op1_register() == value)
        .then(|| instruction.memory_base())
}

fn passed_in(between: &[Instruction], source: Register, into: Register) -> bool {
    let mut source_alive = true;
    let mut into_holds = source == into;

    for instruction in between {
        if instruction.mnemonic() == Mnemonic::Call {
            if !is_callee_saved(into) {
                into_holds = false;
            }

            if !is_callee_saved(source) {
                source_alive = false;
            }

            continue;
        }

        if source_alive && moved_from(instruction, into) == Some(source) {
            into_holds = true;
            continue;
        }

        if writes_register(instruction, into) {
            into_holds = false;
        }

        if writes_register(instruction, source) {
            source_alive = false;
        }
    }

    into_holds
}

pub fn reads_packed_item(body: &[Instruction], layout: &UploadLayout) -> Option<usize> {
    let wanted = [layout.name + layout.name_ptr, layout.name + layout.name_len];
    let head = body
        .iter()
        .take(ARGUMENT_COPY_WITHIN)
        .take_while(|instruction| !writes_register(instruction, Register::RDI));

    let mut found = Vec::new();

    for (at, instruction) in head.enumerate() {
        let Some(item_at) = reads_field(instruction, Register::RDI) else {
            continue;
        };
        let item = instruction.op0_register();

        if !is_callee_saved(item) {
            continue;
        }

        let read: Vec<usize> = body[at + 1..]
            .iter()
            .take_while(|following| !writes_register(following, item))
            .filter_map(|following| reads_field(following, item))
            .collect();

        if wanted.iter().all(|field| read.contains(field)) {
            found.push(item_at);
        }
    }

    only(found)
}

pub fn packs_upload_item(body: &[Instruction], item_at: usize, call_site: usize) -> bool {
    let Some(frame) = frame_size(body) else {
        return false;
    };

    if stack_arguments_read(body, frame) > STACK_ARGUMENTS {
        return false;
    }

    let Some(copy_at) = body
        .iter()
        .take(ARGUMENT_COPY_WITHIN)
        .position(|instruction| {
            instruction.mnemonic() == Mnemonic::Mov
                && instruction.op0_kind() == OpKind::Register
                && instruction.op1_kind() == OpKind::Register
                && instruction.op1_register() == Register::RSI
                && is_callee_saved(instruction.op0_register())
        })
    else {
        return false;
    };
    let Some(call_at) = body
        .iter()
        .position(|instruction| instruction.ip() as usize == call_site)
    else {
        return false;
    };

    if call_at <= copy_at {
        return false;
    }

    let item = body[copy_at].op0_register();
    let before_call = &body[copy_at + 1..call_at];

    for (at, instruction) in before_call.iter().enumerate() {
        if let Some(args) = stores_register_field(instruction, item, item_at)
            && passed_in(&before_call[at + 1..], args, Register::RSI)
        {
            return true;
        }

        if writes_register(instruction, item) {
            break;
        }
    }

    false
}

fn is_hash_load(instruction: &Instruction) -> bool {
    instruction.mnemonic() == Mnemonic::Mov
        && instruction.op0_register() == Register::RCX
        && instruction.op1_kind() == OpKind::Immediate64
}

fn preceded_by(
    instructions: &[Instruction],
    at: usize,
    within: usize,
    wanted: impl Fn(&Instruction) -> bool,
) -> bool {
    instructions[at.saturating_sub(within)..at]
        .iter()
        .any(wanted)
}

pub fn remove_calls(
    after: &[Instruction],
    target_of: impl Fn(usize) -> Option<usize>,
    is_on_click: impl Fn(usize) -> bool,
    is_child: impl Fn(usize) -> bool,
) -> Option<RemoveCalls> {
    let slot_calls: Vec<usize> = (0..after.len())
        .filter(|&at| is_slot_call(&after[at]))
        .collect();
    let target = |at: usize| slot_call(&after[at]).and_then(&target_of);

    let translate_at = *slot_calls
        .iter()
        .find(|&&at| preceded_by(after, at, HASH_BEFORE_CALL, is_hash_load))?;
    let translate = target(translate_at)?;

    let on_click_at = *slot_calls
        .iter()
        .filter(|&&at| at > translate_at)
        .find(|&&at| target(at).is_some_and(|called| called != translate))?;
    let on_click = target(on_click_at).filter(|&called| is_on_click(called))?;

    let child_at = *slot_calls.iter().find(|&&at| at > on_click_at)?;
    let child = target(child_at).filter(|&called| is_child(called))?;

    Some(RemoveCalls {
        translate,
        on_click,
        child,
        child_site: after[child_at].ip() as usize,
    })
}

pub fn id_layout(around: &[Instruction], lea_at: usize, name_len: usize) -> Option<IdLayout> {
    let lea = around.get(lea_at)?;
    let name_register = lea.op0_register();

    let is_store = |instruction: &Instruction| {
        instruction.mnemonic() == Mnemonic::Mov
            && instruction.op0_kind() == OpKind::Memory
            && instruction.memory_base() == Register::RSP
            && instruction.memory_index() == Register::None
    };

    let first = around[..lea_at]
        .iter()
        .rposition(|instruction| !is_store(instruction))
        .map_or(0, |at| at + 1);
    let last = around[lea_at + 1..]
        .iter()
        .position(|instruction| !is_store(instruction))
        .map_or(around.len(), |at| lea_at + 1 + at);

    let stores: Vec<&Instruction> = around[first..lea_at]
        .iter()
        .chain(&around[lea_at + 1..last])
        .collect();

    let base = stores
        .iter()
        .map(|store| store.memory_displacement64())
        .min()?;
    let offset = |store: &Instruction| (store.memory_displacement64() - base) as usize;

    let mut name_at = None;
    let mut len_at = None;
    let mut tags = Vec::new();

    for store in &stores {
        let at = offset(store);

        match store.op1_kind() {
            OpKind::Register if store.op1_register() == name_register => name_at = Some(at),
            OpKind::Immediate8 => tags.push((at, store.immediate8())),
            OpKind::Immediate32to64 if store.immediate(1) == name_len as u64 => len_at = Some(at),
            _ => {}
        }
    }

    let end = stores
        .iter()
        .map(|store| offset(store) + store.memory_size().size())
        .max()?;

    (end <= ID_BYTES && !tags.is_empty()).then_some(IdLayout {
        name_at: name_at?,
        len_at: len_at?,
        tags,
    })
}

fn stored_at(instruction: &Instruction, base: Register) -> Option<usize> {
    (matches!(instruction.mnemonic(), Mnemonic::Mov | Mnemonic::And)
        && instruction.op0_kind() == OpKind::Memory
        && instruction.memory_base() == base
        && instruction.memory_index() == Register::None)
        .then(|| instruction.memory_displacement64() as usize)
}

fn is_immediate(kind: OpKind) -> bool {
    matches!(
        kind,
        OpKind::Immediate8
            | OpKind::Immediate8to64
            | OpKind::Immediate16
            | OpKind::Immediate32
            | OpKind::Immediate32to64
    )
}

fn is_zeroing(instruction: &Instruction) -> Option<Register> {
    if instruction.op_count() < 2 || instruction.op0_kind() != OpKind::Register {
        return None;
    }

    let written = instruction.op0_register();

    gpr(written)?;

    let zeroes = match instruction.mnemonic() {
        Mnemonic::Xor => {
            instruction.op1_kind() == OpKind::Register && instruction.op1_register() == written
        }

        Mnemonic::Mov => is_immediate(instruction.op1_kind()) && instruction.immediate(1) == 0,

        _ => false,
    };

    zeroes.then_some(written)
}

fn first_zero_word_store(built: &[Instruction], base: Register) -> Option<usize> {
    let mut zeroed = Vec::new();

    for instruction in built {
        if let Some(at) = stored_at(instruction, base)
            && instruction.memory_size().size() == WORD as usize
        {
            let zero_immediate =
                is_immediate(instruction.op1_kind()) && instruction.immediate(1) == 0;
            let zero_register = instruction.mnemonic() == Mnemonic::Mov
                && instruction.op1_kind() == OpKind::Register
                && instruction.op1_register().is_gpr64()
                && gpr(instruction.op1_register()).is_some_and(|reg| zeroed.contains(&reg));

            if zero_immediate || zero_register {
                return Some(at);
            }
        }

        if let Some(register) = is_zeroing(instruction)
            && let Some(reg) = gpr(register)
        {
            if !zeroed.contains(&reg) {
                zeroed.push(reg);
            }
        } else if instruction.op_count() > 0
            && instruction.op0_kind() == OpKind::Register
            && !matches!(
                instruction.mnemonic(),
                Mnemonic::Cmp | Mnemonic::Test | Mnemonic::Push
            )
            && let Some(reg) = gpr(instruction.op0_register())
        {
            zeroed.retain(|&kept| kept != reg);
        }
    }

    None
}

pub fn button_layout(
    after: &[Instruction],
    calls: &RemoveCalls,
    icon: u16,
) -> Option<ButtonLayout> {
    let child_at = after
        .iter()
        .position(|instruction| instruction.ip() as usize == calls.child_site)?;
    let click_at = after[..child_at].iter().rposition(is_slot_call)?;
    let translate_at = after[..click_at].iter().rposition(is_slot_call)?;
    let text = after[..translate_at]
        .iter()
        .rev()
        .take(TEXT_OUT_WITHIN)
        .find(|instruction| {
            instruction.mnemonic() == Mnemonic::Lea
                && instruction.op0_register() == Register::RDI
                && instruction.memory_base() == Register::RSP
        })
        .map(|instruction| instruction.memory_displacement64() as usize)?;

    let built = &after[translate_at + 1..click_at];
    let label = built.windows(LABEL_COPY_WITHIN).find_map(|run| {
        let last = LABEL_LAST_WORD * WORD as usize;
        let word = run[0].op0_register();

        (reads_field(&run[0], Register::RSP) == Some(text + last)).then_some(())?;

        run[1..]
            .iter()
            .filter(|store| store.op1_kind() == OpKind::Register && store.op1_register() == word)
            .find_map(|store| stored_at(store, store.memory_base()))?
            .checked_sub(last)
    })?;

    let handler = first_zero_word_store(built, Register::RSI)?;
    let icon = built
        .iter()
        .filter(|store| is_immediate(store.op1_kind()))
        .filter_map(|store| Some((stored_at(store, Register::RSI)?, store)))
        .find(|(_, store)| store.immediate(1) as u16 == icon)
        .map(|(at, _)| at)?;

    (label == ID_BYTES && handler >= label + LABEL_WORDS * WORD as usize && icon > handler)
        .then_some(ButtonLayout {
            label,
            handler,
            icon,
        })
}

fn agreed<T: PartialEq + Copy>(found: impl IntoIterator<Item = T>) -> Option<T> {
    let found: Vec<T> = found.into_iter().collect();
    let (&first, rest) = found.split_first()?;

    rest.iter().all(|other| *other == first).then_some(first)
}

fn named(image: &MainImage, address: usize, name: &[u8]) -> bool {
    image.readable(address, name.len()) == Some(name)
}

fn slot_target(image: &MainImage, slot: usize) -> Option<usize> {
    asm::read_word(image, slot).filter(|&target| image.is_code(target))
}

fn immediate_into(instruction: &Instruction, register: Register) -> Option<usize> {
    (instruction.mnemonic() == Mnemonic::Mov
        && instruction.op0_kind() == OpKind::Register
        && gpr(instruction.op0_register()) == gpr(register)
        && matches!(
            instruction.op1_kind(),
            OpKind::Immediate32 | OpKind::Immediate32to64
        ))
    .then(|| instruction.immediate(1) as usize)
}

fn pushed_count(body: &[Instruction], at: usize) -> Option<usize> {
    let pop = body.get(at)?;
    let push = body.get(at.checked_sub(1)?)?;

    (push.mnemonic() == Mnemonic::Push
        && matches!(
            push.op0_kind(),
            OpKind::Immediate8to64 | OpKind::Immediate32to64
        )
        && pop.mnemonic() == Mnemonic::Pop
        && pop.op0_register() == Register::RCX)
        .then(|| push.immediate(0) as usize)
}

fn repeated_count(body: &[Instruction], at: usize) -> Option<usize> {
    (at.saturating_sub(COUNT_SET_WITHIN)..at)
        .rev()
        .find_map(|set| {
            immediate_into(&body[set], Register::RCX).or_else(|| pushed_count(body, set))
        })
}

fn copied_bytes(body: &[Instruction], at: usize) -> Option<usize> {
    let instruction = &body[at];

    if instruction.has_rep_prefix() {
        let unit = match instruction.mnemonic() {
            Mnemonic::Movsb => 1,
            Mnemonic::Movsq => WORD as usize,
            _ => return None,
        };

        return Some(repeated_count(body, at)? * unit);
    }

    if is_slot_call(instruction) {
        return body[at.saturating_sub(COPY_ARGUMENTS_WITHIN)..at]
            .iter()
            .find_map(|argument| immediate_into(argument, Register::RDX));
    }

    None
}

fn copies(body: &[Instruction]) -> Vec<usize> {
    (0..body.len())
        .filter_map(|at| copied_bytes(body, at))
        .collect()
}

fn fits_scratch(sizes: &[usize]) -> bool {
    !sizes.is_empty() && sizes.iter().all(|&size| size <= SCRATCH_BYTES)
}

pub fn is_on_click(body: &[Instruction]) -> bool {
    let Some(boxing) = body.iter().position(is_slot_call) else {
        return false;
    };
    let arguments = &body[boxing.saturating_sub(BOX_ARGUMENTS_WITHIN)..boxing];

    let passes_box = arguments
        .iter()
        .any(|instruction| moved_from(instruction, Register::RDI) == Some(Register::RDX))
        && arguments
            .iter()
            .any(|instruction| moved_from(instruction, Register::RSI) == Some(Register::RCX));

    passes_box && fits_scratch(&copies(body))
}

pub fn is_child(body: &[Instruction]) -> bool {
    let element = body.iter().find_map(|instruction| {
        (instruction.mnemonic() == Mnemonic::Imul && instruction.op_count() == 3)
            .then(|| instruction.immediate(2) as usize)
    });
    let copied = copies(body);

    element.is_some_and(|size| size <= SCRATCH_BYTES)
        && copied.len() >= LEAST_CHILD_COPIES
        && fits_scratch(&copied)
}

fn has_shape(image: &MainImage, start: usize, shape: fn(&[Instruction]) -> bool) -> bool {
    shape(&function_body(image, start, SHAPE_DECODE))
}

fn function_body(image: &MainImage, start: usize, reach: usize) -> Vec<Instruction> {
    image
        .code(start, reach)
        .map(|code| until_return(decode(code, start)))
        .unwrap_or_default()
}

fn key_sites(image: &MainImage, key: &[u8]) -> Vec<usize> {
    let mut sites = image.lea_references(&image.find_data(key));

    let word = key.get(..KEY_WORD).map(|word| {
        word.iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<Vec<_>>()
            .join(" ")
    });

    if let Some(Ok(pattern)) = word.map(|word| word.parse::<Pattern>()) {
        sites.extend(
            image
                .find_all(&pattern)
                .into_iter()
                .filter_map(|operand| operand.checked_sub(IMMEDIATE_OPERAND_AT)),
        );
    }

    sites
}

fn upload_layout(image: &MainImage) -> Option<UploadLayout> {
    agreed(
        key_sites(image, FILE_SIZE_KEY)
            .into_iter()
            .filter_map(|site| {
                let before = decode_up_to(image, site, SERIALIZER_BACK)?;
                let after = decode(image.code(site, SERIALIZER_AHEAD)?, site);

                let fields =
                    upload_fields(&before, &after, |address, name| named(image, address, name))?;

                let reader_slot = before
                    .iter()
                    .find(|instruction| instruction.ip() as usize == fields.reader_call)
                    .and_then(slot_call)?;
                let reader = slot_target(image, reader_slot)?;
                let (name_ptr, name_len) =
                    string_fields(&decode(image.code(reader, READER_DECODE)?, reader))?;

                Some(UploadLayout {
                    name: fields.name,
                    name_ptr,
                    name_len,
                    size: fields.size,
                })
            }),
    )
}

fn direct_target(instruction: &Instruction) -> Option<usize> {
    matches!(instruction.mnemonic(), Mnemonic::Call | Mnemonic::Jmp)
        .then(|| instruction.near_branch_target() as usize)
        .filter(|&target| target != 0)
}

fn reaches_target(image: &MainImage, start: usize, target: usize, depth: usize) -> bool {
    if start == target {
        return true;
    }

    if depth == 0 {
        return false;
    }

    let Some(body) = image.function_code(start).map(until_return) else {
        return false;
    };

    for instruction in &body {
        let callee = slot_call(instruction)
            .and_then(|slot| slot_target(image, slot))
            .or_else(|| direct_target(instruction));

        let Some(next) = callee else {
            continue;
        };

        if next == target {
            return true;
        }

        if next != start
            && image
                .function_at(next)
                .is_some_and(|range| range.start == next)
            && reaches_target(image, next, target, depth - 1)
        {
            return true;
        }
    }

    false
}

fn sole_caller_function(image: &MainImage, target: usize) -> Option<Range<usize>> {
    let slots = image.words_within(target..target + 1);
    let call_site = only(image.call_references(&slots))?;

    image.function_at(call_site)
}

fn direct_tile_function(
    image: &MainImage,
    layout: &UploadLayout,
) -> Option<(usize, Vec<Instruction>)> {
    let prologue = TILE_PROLOGUE.parse::<Pattern>().ok()?;
    let sites = image.lea_references(&image.find_data(TILE_MEDIA));

    let found: Vec<(usize, Vec<Instruction>)> = sites
        .into_iter()
        .filter_map(|site| {
            let (from, code) = image.code_before(site, TILE_REACH)?;

            let start = from + *prologue.find_all(code).last()?;
            let body = function_body(image, start, FUNCTION_DECODE);

            let reaches = body
                .iter()
                .any(|instruction| instruction.ip() as usize == site);

            (reaches && reads_upload(&body, layout)).then_some((start, body))
        })
        .collect();

    only(found)
}

fn packed_tile_function(
    image: &MainImage,
    layout: &UploadLayout,
) -> Option<(usize, Vec<Instruction>)> {
    let media_sites = image.lea_references(&image.find_data(TILE_MEDIA));
    let (media_start, item_at) = only(media_sites.into_iter().filter_map(|site| {
        let range = image.function_at(site)?;
        let body = until_return(image.function_code(range.start)?);
        let item_at = reads_packed_item(&body, layout)?;

        Some((range.start, item_at))
    }))?;

    let mut found: Vec<(usize, Vec<Instruction>)> = Vec::new();

    for remove_site in image.lea_references(&image.find_data(TILE_REMOVE)) {
        let Some(actions) = image.function_at(remove_site) else {
            continue;
        };
        let Some(wrapper) = sole_caller_function(image, actions.start) else {
            continue;
        };
        let Some(tile) = sole_caller_function(image, wrapper.start) else {
            continue;
        };

        if found.iter().any(|(start, _)| *start == tile.start) {
            continue;
        }

        let Some(body) = image.function_code(tile.start).map(until_return) else {
            continue;
        };
        let packs_media = body.iter().any(|instruction| {
            let Some(called) = slot_call(instruction).and_then(|slot| slot_target(image, slot))
            else {
                return false;
            };

            packs_upload_item(&body, item_at, instruction.ip() as usize)
                && reaches_target(image, called, media_start, PACKED_MEDIA_HOPS)
        });

        if packs_media {
            found.push((tile.start, body));
        }
    }

    only(found)
}

fn tile_function(image: &MainImage, layout: &UploadLayout) -> Option<(usize, Vec<Instruction>)> {
    direct_tile_function(image, layout).or_else(|| packed_tile_function(image, layout))
}

fn decodes_to(image: &MainImage, start: usize, site: usize) -> bool {
    let Some(code) = site
        .checked_sub(start)
        .and_then(|len| image.code(start, len))
    else {
        return false;
    };

    let body = decode(code, start);

    body.last()
        .is_some_and(|last| last.next_ip() as usize == site)
        && !body
            .iter()
            .any(|instruction| instruction.mnemonic() == Mnemonic::Ret)
}

fn only_caller(image: &MainImage, slot: usize, site: usize) -> bool {
    image.call_references(&[slot]) == [site]
}

fn actions_chain(image: &MainImage, tile_body: &[Instruction]) -> Option<Chain> {
    let remove_sites = image.lea_references(&image.find_data(TILE_REMOVE));

    let mut found = Vec::new();

    for call in tile_body
        .iter()
        .filter(|instruction| is_slot_call(instruction))
    {
        let Some(wrapper_slot) = slot_call(call) else {
            continue;
        };
        let Some(wrapper) = slot_target(image, wrapper_slot) else {
            continue;
        };

        for inner in function_body(image, wrapper, WRAPPER_DECODE)
            .iter()
            .filter(|instruction| is_slot_call(instruction))
        {
            let Some(actions_slot) = slot_call(inner) else {
                continue;
            };
            let Some(actions) = slot_target(image, actions_slot) else {
                continue;
            };

            let removes = remove_sites.iter().copied().filter(|&site| {
                site > actions && site - actions < ACTIONS_REACH && decodes_to(image, actions, site)
            });

            for remove_site in removes {
                let sole = only_caller(image, wrapper_slot, call.ip() as usize)
                    && only_caller(image, actions_slot, inner.ip() as usize);

                if sole {
                    found.push(Chain {
                        actions,
                        remove_site,
                    });
                }
            }
        }
    }

    only(found)
}

pub fn publish(kit: Kit) {
    let _ = KIT.set(kit);
}

pub fn resolve(image: &MainImage) -> Option<Kit> {
    let layout = upload_layout(image).part("layout")?;
    let (tile, body) = tile_function(image, &layout).part("tile, body")?;
    let chain = actions_chain(image, &body).part("chain")?;

    let mut around = decode_up_to(image, chain.remove_site, ID_STORES_BACK).part("around")?;

    let lea_at = around.len();

    around.extend(decode(
        image.code(chain.remove_site, REMOVE_DECODE)?,
        chain.remove_site,
    ));

    let id = id_layout(&around, lea_at, TILE_REMOVE.len()).part("id")?;
    let calls = remove_calls(
        &around[lea_at..],
        |slot| slot_target(image, slot),
        |called| has_shape(image, called, is_on_click),
        |called| has_shape(image, called, is_child),
    )
    .part("calls")?;

    if chain.remove_site >= calls.child_site || calls.child_site - chain.actions >= ACTIONS_REACH {
        return None;
    }

    let names = icon_names(image).part("names")?;
    let button =
        button_layout(&around[lea_at..], &calls, icon_index(names, REMOVE_ICON)?).part("button")?;

    Some(Kit {
        tile,
        layout,
        id,
        calls,
        button,
        anonymised_icon: icon_index(names, ANONYMISED_ICON)?,
        own_name_icon: icon_index(names, OWN_NAME_ICON)?,
    })
}

fn read_word(address: usize) -> usize {
    unsafe { (address as *const usize).read_unaligned() }
}

fn file_of(layout: &UploadLayout, item: usize) -> Option<FileKey> {
    let name = item.checked_add(layout.name)?;
    let ptr = read_word(name + layout.name_ptr) as *const u8;
    let len = read_word(name + layout.name_len);

    if ptr.is_null() || len == 0 || len > LONGEST_NAME {
        return None;
    }

    let bytes = unsafe { std::slice::from_raw_parts(ptr, len) };

    Some(FileKey {
        filename: std::str::from_utf8(bytes).ok()?.to_owned(),
        file_size: read_word(item.checked_add(layout.size)?) as u64,
    })
}

fn interned(file: FileKey) -> Option<&'static FileKey> {
    let mut files = FILES.lock();

    if let Some(known) = files.iter().find(|known| ***known == file) {
        return Some(known);
    }

    if files.len() >= FILES_KEPT {
        return None;
    }

    let leaked: &'static FileKey = Box::leak(Box::new(file));

    files.push(leaked);

    Some(leaked)
}

impl Marks {
    fn by_default(&self) -> bool {
        self.by_default.unwrap_or_else(|| {
            plugin_switches::is_switched_on(
                anonymise_file_names::ID,
                anonymise_file_names::BY_DEFAULT,
            )
        })
    }

    fn anonymises(&self, file: &FileKey) -> bool {
        self.files
            .iter()
            .find(|marked| marked.file == *file)
            .map_or_else(|| self.by_default(), |marked| marked.anonymise)
    }

    fn learn(&mut self, file: &FileKey, anonymise: bool, default: bool) {
        self.files.retain(|marked| marked.file != *file);

        if anonymise != default {
            self.files.push(Marked {
                file: file.clone(),
                anonymise,
            });
        }
    }
}

fn parse_marks(answer: &Value) -> Option<Marks> {
    let by_default = answer.get(anonymise_file_names::BY_DEFAULT)?.as_bool()?;
    let files = answer
        .get("files")?
        .as_array()?
        .iter()
        .filter_map(|file| {
            Some(Marked {
                file: FileKey {
                    filename: file.get("filename")?.as_str()?.to_owned(),
                    file_size: file.get("file_size")?.as_u64()?,
                },
                anonymise: file.get("anonymise")?.as_bool()?,
            })
        })
        .collect();

    Some(Marks {
        by_default: Some(by_default),
        files,
    })
}

fn marks_question() -> Request {
    Request::Query {
        plugin: anonymise_file_names::ID.to_owned(),
        question: anonymise_file_names::MARKS.to_owned(),
    }
}

fn answered_marks(response: Response) -> Option<Marks> {
    match response {
        Response::Answer { answer } => Some(parse_marks(&answer).unwrap_or_default()),
        _ => None,
    }
}

fn anonymises(file: &FileKey) -> bool {
    MARKS.latest().unwrap_or_default().anonymises(file)
}

fn switched_to(response: Option<Response>) -> Option<bool> {
    match response? {
        Response::Answer { answer } => answer.get("anonymise")?.as_bool(),
        _ => None,
    }
}

fn learn(file: &FileKey, anonymise: bool) -> bool {
    let default = MARKS.latest().unwrap_or_default().by_default();

    MARKS.edit_or_default(|marks| marks.learn(file, anonymise, default))
}

fn switch(file: &'static FileKey) {
    let anonymise = !anonymises(file);

    learn(file, anonymise);

    fire(
        "switching a file's name",
        Request::Control {
            plugin: anonymise_file_names::ID.to_owned(),
            control: anonymise_file_names::FILE.to_owned(),
            input: json!({
                "filename": file.filename,
                "file_size": file.file_size,
                "anonymise": anonymise,
            }),
        },
        |response| match switched_to(response) {
            Some(anonymise) => {
                if learn(file, anonymise) {
                    redraw();
                }
            }

            None => MARKS.expire(),
        },
    );
}

extern "C-unwind" fn clicked(
    file: *const FileKey,
    _event: *const c_void,
    window: *mut c_void,
    _app: *mut c_void,
) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        if let Some(file) = unsafe { file.as_ref() } {
            switch(file);
        }

        settings_view::refresh_window(window);
    }));
}

fn button_id(layout: &IdLayout, remove: *const u8) -> Option<[u8; ID_BYTES]> {
    let mut id = [0_u8; ID_BYTES];

    unsafe { std::ptr::copy_nonoverlapping(remove, id.as_mut_ptr(), ID_BYTES) };

    if layout.tags.iter().any(|&(at, tag)| id[at] != tag) {
        return None;
    }

    id[layout.name_at..layout.name_at + 8]
        .copy_from_slice(&(ID_NAME.as_ptr() as usize).to_le_bytes());
    id[layout.len_at..layout.len_at + 8].copy_from_slice(&ID_NAME.len().to_le_bytes());

    Some(id)
}

fn build(kit: &Kit, item: usize, remove: *const u8, out: *mut u8) -> bool {
    if !plugin_switches::is_on(anonymise_file_names::ID) {
        return false;
    }

    let Some(file) = file_of(&kit.layout, item) else {
        return false;
    };
    let anonymise = anonymises(&file);
    let Some(file) = interned(file) else {
        return false;
    };
    let Some(id) = button_id(&kit.id, remove) else {
        return false;
    };

    let (key, text, icon) = if anonymise {
        (KEEP_KEY, KEEP_TEXT, kit.anonymised_icon)
    } else {
        (ANONYMISE_KEY, ANONYMISE_TEXT, kit.own_name_icon)
    };

    let mut label = [0_usize; LABEL_WORDS];
    let mut made = Scratch::new();

    function::<Translate>(kit.calls.translate)(
        label.as_mut_ptr(),
        key.as_ptr(),
        key.len(),
        message_hash(key),
        &static_default(text),
    );
    made.put(0, &id);

    for (word, value) in label.iter().enumerate() {
        made.put(
            kit.button.label + word * size_of::<usize>(),
            &value.to_le_bytes(),
        );
    }

    made.put(kit.button.icon, &u32::from(icon).to_le_bytes());

    function::<OnClickFn>(kit.calls.on_click)(out, made.at(), file, &CLICK_VTABLE);

    true
}

#[allow(clippy::too_many_arguments)]
extern "C-unwind" fn tile_detour(
    out: *mut u8,
    item: *const u8,
    third: usize,
    fourth: usize,
    fifth: usize,
    sixth: usize,
    seventh: usize,
    eighth: usize,
) -> *mut u8 {
    let original = TILE_ORIGINAL.get();
    let _drawing = ScopedCell::enter(&CURRENT_TILE, item as usize);

    original(out, item, third, fourth, fifth, sixth, seventh, eighth)
}

extern "C-unwind" fn child_detour(out: *mut u8, bar: *mut u8, remove: *mut u8) -> *mut u8 {
    let original = CHILD_ORIGINAL.get();
    let item = CURRENT_TILE.with(Cell::get);

    if let Some(kit) = KIT.get()
        && item != 0
    {
        let mut button = Scratch::new();
        let mut joined = Scratch::new();

        let built = catch_unwind(AssertUnwindSafe(|| {
            build(kit, item, remove.cast_const(), button.at())
        }));

        if built.unwrap_or(false) {
            original(joined.at(), bar, button.at());

            return original(out, joined.at(), remove);
        }
    }

    original(out, bar, remove)
}

pub struct UploadTile;

impl Hook for UploadTile {
    fn id(&self) -> &'static str {
        HookName::UploadTile.id()
    }

    fn name(&self) -> Option<HookName> {
        Some(HookName::UploadTile)
    }

    fn summary(&self) -> &'static str {
        "remembers which file a message box attachment tile draws, for its name switch (Anonymise \
         File Names)"
    }

    fn requires(&self) -> &'static [Need] {
        &[Need::Kit(KitId::FileName)]
    }

    fn locate(&self, _image: &MainImage, kits: &Kits, _found: &mut Found) -> Located {
        kits.file_name
            .as_ref()
            .map_or(Located::NotFound, |kit| Located::At(kit.tile))
    }

    unsafe fn install(
        &self,
        target: *mut u8,
        _kits: &Kits,
        _found: &Found,
    ) -> Result<InlineHook, HookError> {
        let installed = unsafe {
            InlineHook::install_with(target, tile_detour as *const u8, |trampoline| {
                TILE_ORIGINAL.set(trampoline as usize);
            })
        }?;

        Ok(installed)
    }
}

pub struct FileNameToggle;

impl Hook for FileNameToggle {
    fn id(&self) -> &'static str {
        "file-name-toggle"
    }

    fn summary(&self) -> &'static str {
        "puts a keep-its-name switch beside each file's remove button in the message box \
         (Anonymise File Names)"
    }

    fn requires(&self) -> &'static [Need] {
        &[Need::Kit(KitId::FileName), Need::Hook(HookName::UploadTile)]
    }

    fn locate(&self, _image: &MainImage, kits: &Kits, _found: &mut Found) -> Located {
        kits.file_name
            .as_ref()
            .map_or(Located::NotFound, |kit| Located::At(kit.calls.child_site))
    }

    unsafe fn install(
        &self,
        target: *mut u8,
        _kits: &Kits,
        _found: &Found,
    ) -> Result<InlineHook, HookError> {
        let Some(kit) = KIT.get() else {
            return Err(HookError::Unresolved { ip: target as u64 });
        };

        CHILD_ORIGINAL.set(kit.calls.child);

        let installed = unsafe { InlineHook::redirect_call(target, child_detour as *const u8) }?;

        plugin_switches::refresh_in_background();

        Ok(installed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn named(filename: &str) -> FileKey {
        FileKey {
            filename: filename.to_owned(),
            file_size: 5,
        }
    }

    #[test]
    fn a_switched_file_is_marked_until_it_is_back_at_the_default() {
        let mut marks = parse_marks(&json!({
            "anonymise_by_default": true,
            "files": [{ "filename": "a.txt", "file_size": 5, "anonymise": false }],
        }))
        .unwrap();

        assert!(!marks.anonymises(&named("a.txt")));
        assert!(marks.anonymises(&named("b.txt")));

        marks.learn(&named("b.txt"), false, true);
        marks.learn(&named("a.txt"), true, true);

        assert!(marks.anonymises(&named("a.txt")));
        assert!(!marks.anonymises(&named("b.txt")));
        assert_eq!(marks.files.len(), 1);
    }

    #[test]
    fn a_plugin_that_is_off_leaves_no_marks() {
        let answered = |answer| answered_marks(Response::Answer { answer });

        assert_eq!(answered(Value::Null), Some(Marks::default()));
        assert_eq!(answered_marks(Response::Started), None);
    }

    const CLONE_AT: usize = 0x193c1cb0;
    const CLONE: &str = "55 48 89 e5 41 57 41 56 41 54 53 49 89 fe 48 8b 5e 10 48 85 db 74 31 4c 8b 66 08 ff \
         15 ff a2 9d 00 be 01 00 00 00 48 89 df ff 15 59 a1 9d 00 48 85 c0 74 31 49 89 c7 48 \
         89 c7 4c 89 e6 48 89 da ff 15 32 a8 9d 00";
    const VALUE_AT: usize = 0x190aba90;
    const VALUE: &str = "41 57 41 56 41 55 41 54 53 48 83 ec 20 48 89 fb 4c 8b 7e 08 4c 8b 76 10 48 8d 7c 24 \
         08 b9 01 00 00 00 41 b8 01 00 00 00 4c 89 f6 31 d2 ff 15 4d 1b cf 00 4c 8b 64 24 10 \
         83 7c 24 08 01 74 43 4c 8b 6c 24 18 4d 85 f6 74 0f 4c 89 ef 4c 89 fe 4c 89 f2 ff 15 \
         40 0a cf 00";
    const INLINE_KEYS_AT: usize = 0x179c10e8;
    const INLINE_KEYS: &str = "48 8d 7c 24 20 be 08 00 00 00 b9 01 00 00 00 41 b8 01 00 00 00 31 d2 ff 15 0b c5 3d \
         02 48 8b 7c 24 28 83 7c 24 20 01 0f 84 9b 01 00 00 48 8d 44 24 20 48 8b 48 10 48 ba \
         66 69 6c 65 6e 61 6d 65 48 89 11 48 89 7c 24 08 48 89 4c 24 10 48 c7 44 24 18 08 00 \
         00 00 49 8d b6 e8 01 00 00 48 89 c7 ff 15 ea 45 58 02 48 83 7c 24 20 ff 0f 84 83 01 \
         00 00 48 8d 84 24 10 01 00 00 48 8d 74 24 20 b9 09 00 00 00 48 89 c7 f3 48 a5 48 8d \
         7c 24 20 48 8d b4 24 80 00 00 00 48 8d 54 24 08 48 89 c1 ff 15 03 79 3e 02 48 8d 74 \
         24 28 48 8d 84 24 c8 00 00 00 b9 09 00 00 00 48 89 c7 f3 48 a5 48 83 38 ff 74 0d 48 \
         8d bc 24 c8 00 00 00 e8 06 33 fc ff 48 8d 7c 24 20 be 09 00 00 00 b9 01 00 00 00 41 \
         b8 01 00 00 00 31 d2 ff 15 3b c4 3d 02 48 8b 7c 24 28 83 7c 24 20 01 0f 84 cb 00 00 \
         00 48 8d 44 24 20 48 8b 48 10 48 ba 66 69 6c 65 5f 73 69 7a 48 89 11 c6 41 08 65 48 \
         89 7c 24 08 48 89 4c 24 10 48 c7 44 24 18 09 00 00 00 49 81 c6 88 03 00 00 48 89 c7 \
         4c 89 f6 ff 15 7b 54 69 02";
    const INLINE_FILE_SIZE_AT: usize = 0x179c11ee;
    const NEW_ON_CLICK: &str = "41 57 41 56 53 48 89 f3 49 89 fe 48 89 d7 48 89 ce ff 15 80 18 a6 0a 49 89 c7 48 8b \
         43 40 48 85 c0 74 0f 48 ff 08 75 0a 48 8d 7b 40 ff 15 c5 c5 93 0a 4c 89 7b 40 48 8d \
         05 c2 ec 29 0a 48 89 43 48 b9 0b 00 00 00 4c 89 f7 48 89 de f3 48 a5 4c 89 f0 5b 41 \
         5e 41 5f c3";
    const NEW_CHILD: &str = "41 57 41 56 41 54 53 50 49 89 d7 48 89 f3 49 89 fe 4c 8b a6 90 02 00 00 4c 3b a6 80 \
         02 00 00 75 0d 48 8d bb 80 02 00 00 ff 15 8f f9 4d 08 49 6b fc 58 48 03 bb 88 02 00 \
         00 b9 0b 00 00 00 4c 89 fe f3 48 a5 49 ff c4 4c 89 a3 90 02 00 00 ba c8 02 00 00 4c \
         89 f7 48 89 de ff 15 76 fd 3c 08 4c 89 f0 48 83 c4 08 5b 41 5c 41 5e 41 5f c3";
    const SERIALIZER_AT: usize = 0x1667bef6;
    const SERIALIZER: &str = "48 8d 35 b3 fc 27 eb 48 8d 7c 24 08 6a 08 5a e8 10 87 45 f4 49 8d b6 e8 01 00 00 48 \
         8d 7c 24 20 ff 15 e4 24 27 02 49 bf 03 00 00 00 00 00 00 80 48 8d 7c 24 20 48 8b 47 \
         10 48 8d 8c 24 b0 00 00 00 48 89 41 18 0f 10 07 0f 11 41 08 4c 89 39 48 8d 74 24 68 \
         48 8d 54 24 08 e8 de 22 5e f4 48 8d 7c 24 20 e8 9c 6a fc ff 48 8d 35 99 df fa ef 48 \
         8d 7c 24 08 6a 09 5a e8 a8 86 45 f4 48 8d 8c 24 b0 00 00 00 48 83 61 08 00 49 8b 86 \
         88 03 00 00 48 89 41 10 49 8d 47 ff 48 89 01 48 8d 7c 24 20 48 8d 74 24 68 48 8d 54 \
         24 08 e8 8d 22 5e f4 48 8d 7c 24 20 e8 4b 6a fc ff 48 8d 35 a3 e5 70 ef 48 8d 7c 24 \
         08 6a 07 5a e8 57 86 45 f4";
    const ON_CLICK_AT: usize = 0xf424acb;
    const ON_CLICK: &str = "41 57 41 56 53 48 89 f3 49 89 fe 48 89 d7 48 89 ce ff 15 ce 04 63 09 49 89 c7 48 8d \
         7b 40 e8 ab 96 6a fb 4c 89 7b 40 48 8d 05 7f 61 e7 08 48 89 43 48 6a 58 59 4c 89 f7 \
         48 89 de f3 a4 4c 89 f0 5b 41 5e 41 5f c3";
    const CHILD_AT: usize = 0x10c1ec14;
    const CHILD: &str = "41 57 41 56 41 54 53 50 49 89 d7 48 89 f3 49 89 fe 4c 8b a6 90 02 00 00 4c 3b a6 80 \
         02 00 00 75 0d 48 8d bb 80 02 00 00 ff 15 7e 7b e0 07 49 6b fc 58 48 03 bb 88 02 00 \
         00 6a 58 59 4c 89 fe f3 a4 49 ff c4 4c 89 a3 90 02 00 00 b9 c8 02 00 00 4c 89 f7 48 \
         89 de f3 a4";
    const REMOVE_AT: usize = 0xf5e87e8;
    const REMOVE_BUTTON_ICON: u16 = 0x281;
    const REMOVE: &str = "c6 84 24 50 04 00 00 18 48 8d 05 31 ef 4b f2 48 89 84 24 58 04 00 00 48 c7 84 24 60 \
         04 00 00 0b 00 00 00 4c 89 a4 24 48 04 00 00 c6 84 24 40 04 00 00 05 45 84 ed 74 48 \
         48 8d 05 38 ef 4b f2 4c 8d 44 24 30 49 89 00 49 c7 40 08 0b 00 00 00 49 c7 40 10 01 \
         00 00 00 49 83 60 18 00 48 8d 35 1f ef 4b f2 48 8d bc 24 e8 00 00 00 6a 21 5a 48 b9 \
         32 c9 00 5d a9 14 fc 47 ff 15 ea 53 30 09 eb 46 48 8d 05 c4 ee 4b f2 4c 8d 44 24 30 \
         49 89 00 49 c7 40 08 11 00 00 00 49 c7 40 10 01 00 00 00 49 83 60 18 00 48 8d 35 b1 \
         ee 4b f2 48 8d bc 24 e8 00 00 00 6a 1b 5a 48 b9 bc de d1 13 33 6f 01 b0 ff 15 a2 53 \
         30 09 48 8b 8c 24 18 0a 00 00 48 8b 84 24 f8 00 00 00 48 8d 7c 24 30 48 89 47 38 0f \
         10 84 24 e8 00 00 00 0f 11 47 28 48 8d b4 24 40 04 00 00 48 8b 46 20 48 89 47 20 0f \
         10 06 0f 10 4e 10 0f 29 07 0f 29 4f 10 0f 29 06 0f 29 4e 10 48 8b 47 20 48 89 46 20 \
         48 8b 47 28 48 89 46 28 48 8b 47 30 48 89 46 30 48 8b 47 38 48 89 46 38 48 83 66 40 \
         00 c7 46 50 81 02 01 00 48 8b 94 24 10 0a 00 00 ff 15 4e e5 3a 09 48 8d bc 24 40 04 \
         00 00 48 8d b4 24 70 01 00 00 48 8d 54 24 30 ff 15 cb e9 39 09";
    const TILE_HEAD_AT: usize = 0xf900660;
    const TILE_HEAD: &str = "55 41 57 41 56 41 55 41 54 53 48 81 ec 48 04 00 00 4c 89 4c 24 40 4c 89 44 24 60 48 \
         89 c8 48 89 d5 49 89 f6 48 89 bc 24 98 01 00 00 4c 8b a4 24 88 04 00 00 8a 99 d8 00 \
         00 00 8a 89 d9 00 00 00 88 4c 24 2e 48 8d bc 24 70 03 00 00 b9 d8 00 00 00 48 89 c6 \
         f3 a4 8a 80 da 00 00 00 88 44 24 3d 41 b7 01 4c 89 e7 ff 15 4c df fe 08 48 83 c0 10 \
         48 8d bc 24 c0 01 00 00 48 89 c6 e8 6c 9c 45 fb 4c 89 e7 ff 15 2f df fe 08 44 8a b8 \
         b8 00 00 00 49 8b 86 f8 03 00 00 48 89 44 24 50 49 8d be 00 02 00 00 e8 0d d7 35 fb \
         48 89 d1 49 8b be f0 01 00 00 49 8b b6 f8 01 00 00 48 89 c2 ff 15 d6 54 09 09 88 44 \
         24 3e";
    const FILE_SIZE_LEA_AT: usize = 0x1667_bf5e;
    const REMOVE_LEA_AT: usize = 0xf5e_87f0;
    const TRANSLATE_SLOT: usize = 0x188e_dc50;
    const ON_CLICK_SLOT: usize = 0x1899_6e80;
    const CHILD_SLOT: usize = 0x1898_7318;
    const TRANSLATE: usize = 0x1335_e700;
    const PHOENIX_LAYOUT: UploadLayout = UploadLayout {
        name: 0x1e8,
        name_ptr: 8,
        name_len: 0x10,
        size: 0x388,
    };

    fn bytes(hex: &str) -> Vec<u8> {
        hex.split_whitespace()
            .map(|byte| u8::from_str_radix(byte, 16).unwrap())
            .collect()
    }

    fn code(at: usize, hex: &str) -> Vec<Instruction> {
        decode(&bytes(hex), at)
    }

    fn known_names(address: usize, name: &[u8]) -> bool {
        let known: &[(usize, &[u8])] = &[(0x18f_bbb0, FILENAME_KEY), (0x662_9efe, FILE_SIZE_KEY)];

        known.contains(&(address, name))
    }

    fn slots(slot: usize) -> Option<usize> {
        match slot {
            TRANSLATE_SLOT => Some(TRANSLATE),
            ON_CLICK_SLOT => Some(ON_CLICK_AT),
            CHILD_SLOT => Some(CHILD_AT),
            _ => None,
        }
    }

    fn split_at_ip(
        instructions: Vec<Instruction>,
        ip: usize,
    ) -> (Vec<Instruction>, Vec<Instruction>) {
        let at = instructions
            .iter()
            .position(|instruction| instruction.ip() as usize == ip)
            .unwrap();
        let mut before = instructions;

        let after = before.split_off(at);

        (before, after)
    }

    #[test]
    fn string_readers_give_the_pointer_and_length_they_copy() {
        assert_eq!(string_fields(&code(CLONE_AT, CLONE)), Some((8, 0x10)));
        assert_eq!(string_fields(&code(VALUE_AT, VALUE)), Some((8, 0x10)));
        assert_eq!(string_fields(&code(CLONE_AT, &CLONE[..80])), None);
    }

    #[test]
    fn the_upload_serializer_names_the_file_name_and_size_fields() {
        let (before, after) = split_at_ip(code(SERIALIZER_AT, SERIALIZER), FILE_SIZE_LEA_AT);

        let fields = upload_fields(&before, &after, known_names);
        let unnamed = upload_fields(&before, &after, |address, name| {
            name != FILENAME_KEY && known_names(address, name)
        });

        assert_eq!(
            fields,
            Some(SerializerFields {
                name: 0x1e8,
                size: 0x388,
                reader_call: 0x1667_bf16,
            })
        );
        assert_eq!(unnamed, None);
    }

    #[test]
    fn keys_built_from_immediates_name_the_fields_too() {
        let (before, after) = split_at_ip(code(INLINE_KEYS_AT, INLINE_KEYS), INLINE_FILE_SIZE_AT);

        let renamed = INLINE_KEYS.replace("66 69 6c 65 6e 61 6d 65", "66 69 6c 65 6e 61 6d 66");
        let (renamed_before, renamed_after) =
            split_at_ip(code(INLINE_KEYS_AT, &renamed), INLINE_FILE_SIZE_AT);
        let longer =
            INLINE_KEYS.replace("48 c7 44 24 18 09 00 00 00", "48 c7 44 24 18 0a 00 00 00");
        let (longer_before, longer_after) =
            split_at_ip(code(INLINE_KEYS_AT, &longer), INLINE_FILE_SIZE_AT);

        assert_eq!(
            upload_fields(&before, &after, |_, _| false),
            Some(SerializerFields {
                name: 0x1e8,
                size: 0x388,
                reader_call: 0x179c_1148,
            })
        );
        assert_eq!(
            upload_fields(&renamed_before, &renamed_after, |_, _| false),
            None
        );
        assert_eq!(
            upload_fields(&longer_before, &longer_after, |_, _| false),
            None
        );
    }

    #[test]
    fn the_tile_keeps_its_item_and_reads_the_file_name() {
        let tile = code(TILE_HEAD_AT, TILE_HEAD);
        let mut third_argument = bytes(TILE_HEAD);

        third_argument.extend(bytes("48 8b 84 24 90 04 00 00"));

        let elsewhere = UploadLayout {
            name: 0x200,
            ..PHOENIX_LAYOUT
        };

        assert!(reads_upload(&tile, &PHOENIX_LAYOUT));
        assert!(!reads_upload(&tile, &elsewhere));
        assert!(!reads_upload(
            &decode(&third_argument, TILE_HEAD_AT),
            &PHOENIX_LAYOUT
        ));
    }

    #[test]
    fn a_tile_that_overwrites_its_item_first_is_refused() {
        let prologue = "55 41 57 41 56 41 55 41 54 53 48 81 ec 48 04 00 00 49 89 f6";
        let loads = "49 8b be f0 01 00 00 49 8b b6 f8 01 00 00";

        let kept = code(0x1000, &format!("{prologue} {loads}"));
        let overwritten = code(0x1000, &format!("{prologue} 4d 31 f6 {loads}"));
        let narrowed = code(0x1000, &format!("{prologue} 45 31 f6 {loads}"));

        assert!(reads_upload(&kept, &PHOENIX_LAYOUT));
        assert!(!reads_upload(&overwritten, &PHOENIX_LAYOUT));
        assert!(!reads_upload(&narrowed, &PHOENIX_LAYOUT));
    }

    #[test]
    fn the_remove_button_gives_the_id_layout_and_its_calls() {
        let around = code(REMOVE_AT, REMOVE);
        let lea_at = around
            .iter()
            .position(|instruction| instruction.ip() as usize == REMOVE_LEA_AT)
            .unwrap();

        let id = id_layout(&around, lea_at, TILE_REMOVE.len());
        let calls = remove_calls(
            &around[lea_at..],
            slots,
            |called| called == ON_CLICK_AT,
            |called| called == CHILD_AT,
        );
        let refused = remove_calls(&around[lea_at..], slots, |_| true, |_| false);

        assert_eq!(
            id,
            Some(IdLayout {
                name_at: 0x18,
                len_at: 0x20,
                tags: vec![(0x10, 0x18), (0, 5)],
            })
        );
        assert_eq!(id_layout(&around, lea_at, 12), None);
        assert_eq!(
            calls,
            Some(RemoveCalls {
                translate: TRANSLATE,
                on_click: ON_CLICK_AT,
                child: CHILD_AT,
                child_site: 0xf5e_8947,
            })
        );
        assert_eq!(refused, None);
    }

    #[test]
    fn the_remove_button_shows_where_a_button_keeps_its_parts() {
        let around = code(REMOVE_AT, REMOVE);
        let lea_at = around
            .iter()
            .position(|instruction| instruction.ip() as usize == REMOVE_LEA_AT)
            .unwrap();

        let after = &around[lea_at..];

        let calls = remove_calls(after, slots, |_| true, |_| true).unwrap();

        assert_eq!(
            button_layout(after, &calls, REMOVE_BUTTON_ICON),
            Some(ButtonLayout {
                label: 0x28,
                handler: 0x40,
                icon: 0x50,
            })
        );
        assert_eq!(button_layout(after, &calls, REMOVE_BUTTON_ICON + 1), None);
    }

    #[test]
    fn the_button_functions_have_the_shapes_their_layout_comes_from() {
        let body = |hex: &str| until_return(code(0x1000, hex));

        for (on_click, child) in [(ON_CLICK, CHILD), (NEW_ON_CLICK, NEW_CHILD)] {
            assert!(is_on_click(&body(on_click)));
            assert!(is_child(&body(child)));
            assert!(!is_on_click(&body(child)));
            assert!(!is_child(&body(on_click)));
        }

        assert_eq!(copies(&body(NEW_CHILD)), [0x58, 0x2c8]);
        assert_eq!(copies(&body(CHILD)), [0x58, 0x2c8]);
        assert!(!is_child(&body(
            &NEW_CHILD.replace("ba c8 02 00 00", "ba c8 12 00 00")
        )));
    }

    #[test]
    fn the_button_id_is_the_remove_buttons_with_another_name() {
        let layout = IdLayout {
            name_at: 0x18,
            len_at: 0x20,
            tags: vec![(0x10, 0x18), (0, 5)],
        };
        let mut remove = [0_u8; ID_BYTES];

        remove[0] = 5;
        remove[8..16].copy_from_slice(&77_u64.to_le_bytes());
        remove[0x10] = 0x18;

        let id = button_id(&layout, remove.as_ptr()).unwrap();

        remove[0x10] = 0x19;

        assert_eq!(id[0], 5);
        assert_eq!(&id[8..16], &77_u64.to_le_bytes());
        assert_eq!(id[0x10], 0x18);
        assert_eq!(&id[0x18..0x20], &(ID_NAME.as_ptr() as usize).to_le_bytes());
        assert_eq!(&id[0x20..0x28], &ID_NAME.len().to_le_bytes());
        assert_eq!(button_id(&layout, remove.as_ptr()), None);
    }

    #[test]
    fn a_tile_item_gives_the_file_name_and_size() {
        let name = "holiday photo.png";
        let mut item = vec![0_usize; 0x400 / size_of::<usize>()];
        let word = |offset: usize| offset / size_of::<usize>();

        item[word(0x1e8 + 8)] = name.as_ptr() as usize;
        item[word(0x1e8 + 0x10)] = name.len();
        item[word(0x388)] = 123_456;

        let file = file_of(&PHOENIX_LAYOUT, item.as_ptr() as usize);

        item[word(0x1e8 + 0x10)] = LONGEST_NAME + 1;

        assert_eq!(
            file,
            Some(FileKey {
                filename: name.to_owned(),
                file_size: 123_456,
            })
        );
        assert_eq!(file_of(&PHOENIX_LAYOUT, item.as_ptr() as usize), None);
    }

    #[test]
    fn the_plugins_marks_are_read_from_its_answer() {
        let answer = json!({
            "anonymise_by_default": false,
            "files": [
                { "filename": "a.png", "file_size": 3, "anonymise": true },
                { "filename": "broken" }
            ]
        });

        assert_eq!(
            parse_marks(&answer),
            Some(Marks {
                by_default: Some(false),
                files: vec![Marked {
                    file: FileKey {
                        filename: "a.png".to_owned(),
                        file_size: 3,
                    },
                    anonymise: true,
                }],
            })
        );
        assert_eq!(parse_marks(&Value::Null), None);
    }

    #[test]
    fn a_packed_media_helper_names_where_its_args_keep_the_item() {
        let prologue =
            "55 41 57 41 56 41 55 41 54 53 48 81 ec 98 03 00 00 48 89 fe 4c 8b af 00 01 00 00";
        let loads = "49 8b bd f0 01 00 00 49 8b b5 f8 01 00 00";

        let packed = code(0x1000, &format!("{prologue} {loads}"));
        let overwritten = code(0x1000, &format!("{prologue} 4d 31 ed {loads}"));
        let clobbered_rdi = code(
            0x1000,
            &format!(
                "55 41 57 41 56 41 55 41 54 53 48 81 ec 98 03 00 00 31 ff 4c 8b af 00 01 00 00 {loads}"
            ),
        );
        let elsewhere = UploadLayout {
            name: 0x200,
            ..PHOENIX_LAYOUT
        };

        assert_eq!(reads_packed_item(&packed, &PHOENIX_LAYOUT), Some(0x100));
        assert_eq!(reads_packed_item(&packed, &elsewhere), None);
        assert_eq!(reads_packed_item(&overwritten, &PHOENIX_LAYOUT), None);
        assert_eq!(reads_packed_item(&clobbered_rdi, &PHOENIX_LAYOUT), None);
    }

    #[test]
    fn the_outer_tile_packs_its_item_into_the_media_call_args() {
        let prologue = "55 41 57 41 56 41 55 41 54 53 48 81 ec 88 02 00 00 48 89 f5 48 8b 9c 24 c8 02 00 00 48 8b 94 24 c0 02 00 00";
        let pack = "4c 8d a4 24 38 01 00 00 49 89 ac 24 00 01 00 00 48 8b 74 24 30 ff 15 00 00 00 00 4c 89 e6";
        let call = "ff 15 10 00 00 00";

        let tile = code(0x2000, &format!("{prologue} {pack} {call}"));
        let call_site = tile.last().unwrap().ip() as usize;

        let extra_stack = code(
            0x2000,
            &format!("{prologue} 48 8b 84 24 d0 02 00 00 {pack} {call}"),
        );
        let extra_call = extra_stack.last().unwrap().ip() as usize;

        let clobbered_args = code(
            0x2000,
            &format!(
                "{prologue} 4c 8d a4 24 38 01 00 00 49 89 ac 24 00 01 00 00 4d 31 e4 4c 89 e6 {call}"
            ),
        );
        let clobbered_args_call = clobbered_args.last().unwrap().ip() as usize;

        let clobbered_rsi = code(0x2000, &format!("{prologue} {pack} 31 f6 {call}"));
        let clobbered_rsi_call = clobbered_rsi.last().unwrap().ip() as usize;

        let overwritten_item = code(0x2000, &format!("{prologue} 31 ed {pack} {call}"));
        let overwritten_item_call = overwritten_item.last().unwrap().ip() as usize;

        assert!(packs_upload_item(&tile, 0x100, call_site));
        assert!(!packs_upload_item(&tile, 0x108, call_site));
        assert!(!packs_upload_item(&extra_stack, 0x100, extra_call));
        assert!(!packs_upload_item(
            &clobbered_args,
            0x100,
            clobbered_args_call
        ));
        assert!(!packs_upload_item(
            &clobbered_rsi,
            0x100,
            clobbered_rsi_call
        ));
        assert!(!packs_upload_item(
            &overwritten_item,
            0x100,
            overwritten_item_call
        ));
    }

    #[test]
    fn a_zeroed_register_handler_and_wider_button_still_lay_out_cleanly() {
        let canary_remove = REMOVE.replace(
            "48 83 66 40 00 c7 46 50 81 02 01 00",
            "31 c0 48 89 46 40 48 89 46 50 66 c7 46 60 8d 02 c6 46 62 01",
        );
        let around = code(REMOVE_AT, &canary_remove);
        let lea_at = around
            .iter()
            .position(|instruction| instruction.ip() as usize == REMOVE_LEA_AT)
            .unwrap();

        let after = &around[lea_at..];
        let calls = remove_calls(after, Some, |_| true, |_| true).unwrap();

        let nonzero = canary_remove.replace("31 c0 48 89 46 40", "b8 01 00 00 00 48 89 46 40");
        let nonzero_around = code(REMOVE_AT, &nonzero);
        let nonzero_lea = nonzero_around
            .iter()
            .position(|instruction| instruction.ip() as usize == REMOVE_LEA_AT)
            .unwrap();

        let nonzero_after = &nonzero_around[nonzero_lea..];
        let nonzero_calls = remove_calls(nonzero_after, Some, |_| true, |_| true).unwrap();

        let wide_on_click = NEW_ON_CLICK.replace("b9 0b 00 00 00", "b9 0d 00 00 00");
        let wide_child = NEW_CHILD
            .replace("49 6b fc 58", "49 6b fc 68")
            .replace("b9 0b 00 00 00", "b9 0d 00 00 00");

        assert_eq!(
            button_layout(after, &calls, 0x28d),
            Some(ButtonLayout {
                label: 0x28,
                handler: 0x40,
                icon: 0x60,
            })
        );
        assert_eq!(button_layout(after, &calls, 0x28e), None);
        assert_eq!(button_layout(nonzero_after, &nonzero_calls, 0x28d), None);
        assert!(is_on_click(&until_return(code(0x1000, &wide_on_click))));
        assert!(is_child(&until_return(code(0x1000, &wide_child))));
        assert_eq!(
            copies(&until_return(code(0x1000, &wide_child))),
            [0x68, 0x2c8]
        );
    }
}
