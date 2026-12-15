use std::{
    cell::Cell,
    ffi::c_void,
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{
        OnceLock,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use iced_x86::{Instruction, Mnemonic, OpKind, Register};
use parking_lot::Mutex;
use serde_json::{Value, json};
use tracing::warn;
use vibecord_control::Client;

use super::{
    asm::decode,
    platform_icons::{function, gpr, read_usize, synced_before, until_return},
    plugin_switches,
    settings_icon::{icon_index, icon_names},
    settings_view::{self, MessageDefault, message_hash, static_default},
};
use crate::{
    hook::{HookError, InlineHook},
    image::{Located, MainImage},
    registry::Hook,
    scan::Pattern,
};

const PLUGIN: &str = "anonymise-file-names";
const BY_DEFAULT: &str = "anonymise_by_default";
const FILE_CONTROL: &str = "file";
const MARKS_QUESTION: &str = "marks";
const FILENAME_KEY: &[u8] = b"filename";
const FILE_SIZE_KEY: &[u8] = b"file_size";
const IS_CLIP_KEY: &[u8] = b"is_clip";
const TILE_MEDIA: &[u8] = b"tile-media";
const TILE_REMOVE: &[u8] = b"tile-remove";
const TILE_MODIFY: &[u8] = b"tile-modify";
const SERIALIZER_BACK: usize = 0x80;
const SERIALIZER_AHEAD: usize = 0x80;
const SIZE_READ_WITHIN: usize = 8;
const CLONE_DECODE: usize = 0x30;
const TILE_PROLOGUE: &str = "55 41 57 41 56 41 55 41 54 53 48 81 ec ? ? 00 00";
const TILE_REACH: usize = 0x1000;
const FUNCTION_DECODE: usize = 0x2000;
const WRAPPER_DECODE: usize = 0x400;
const ACTIONS_REACH: usize = 0x1000;
const ID_STORES_BACK: usize = 0x20;
const REMOVE_DECODE: usize = 0x200;
const MODIFY_DECODE: usize = 0x200;
const ARGUMENT_COPY_WITHIN: usize = 16;
const HASH_BEFORE_CALL: usize = 2;
const ICON_BEFORE_CALL: usize = 2;
const STACK_ARGUMENTS: u64 = 2;
const WORD: u64 = 8;
const MAKE_SHAPE: &str = "48 89 f8 48 8b 7a 10 48 89 78 38 0f 10 02 0f 11 40 28 0f 10 06 0f 10 4e \
     10 0f 11 00 0f 11 48 10 48 8b 56 20 48 89 50 20 66 89 48 50 66 83 60 52 00 48 83 60 40 00 c3";
const ON_CLICK_SHAPE: &str = "41 57 41 56 53 48 89 f3 49 89 fe 48 89 d7 48 89 ce ff 15 ? ? ? ? 49 \
     89 c7 48 8d 7b 40 e8 ? ? ? ? 4c 89 7b 40 48 8d 05 ? ? ? ? 48 89 43 48 6a 58 59 4c 89 f7 48 89 \
     de f3 a4";
const CHILD_SHAPE: &str = "41 57 41 56 41 54 53 50 49 89 d7 48 89 f3 49 89 fe 4c 8b a6 ? ? ? ? 4c \
     3b a6 ? ? ? ? 75 ? 48 8d bb ? ? ? ? ff 15 ? ? ? ? 49 6b fc 58 48 03 bb ? ? ? ? 6a 58 59 4c 89 \
     fe f3 a4 49 ff c4 4c 89 a3 ? ? ? ? b9 ? ? 00 00 4c 89 f7 48 89 de f3 a4";
const CHILD_BAR_SIZE_AT: usize = 76;
const ID_BYTES: usize = 0x28;
const LABEL_WORDS: usize = 3;
const SCRATCH_BYTES: usize = 0x1000;
const ANONYMISED_ICON: &str = "TextLock";
const OWN_NAME_ICON: &str = "Text";
const KEEP_KEY: &str = "VIBECORD_FILE_NAME_KEEP";
const KEEP_TEXT: &str = "Keep File Name";
const ANONYMISE_KEY: &str = "VIBECORD_FILE_NAME_ANONYMISE";
const ANONYMISE_TEXT: &str = "Anonymise File Name";
const LONGEST_NAME: usize = 4096;
const FILES_KEPT: usize = 4096;
const CONTROL_TIMEOUT: Duration = Duration::from_millis(150);
const QUERY_TIMEOUT: Duration = Duration::from_millis(250);
const MARKS_FRESH: Duration = Duration::from_secs(1);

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
    pub clone_call: usize,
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
struct Chain {
    actions: usize,
    remove_site: usize,
}

#[derive(Clone, Debug)]
struct Kit {
    tile: usize,
    layout: UploadLayout,
    id: IdLayout,
    calls: RemoveCalls,
    make: usize,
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

struct Marks {
    fetched: Option<Instant>,
    by_default: Option<bool>,
    files: Vec<Marked>,
}

#[repr(C)]
struct ClickVtable {
    drop: extern "C" fn(*const FileKey),
    size: usize,
    align: usize,
    call_once: Click,
    call_mut: Click,
    call: Click,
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

struct Drawing(usize);

impl Drawing {
    fn enter(item: usize) -> Self {
        Self(CURRENT_TILE.with(|current| current.replace(item)))
    }
}

impl Drop for Drawing {
    fn drop(&mut self) {
        CURRENT_TILE.with(|current| current.set(self.0));
    }
}

type Click = extern "C-unwind" fn(*const FileKey, *const c_void, *mut c_void, *mut c_void);
type TileFn =
    extern "C-unwind" fn(*mut u8, *const u8, usize, usize, usize, usize, usize, usize) -> *mut u8;
type ChildFn = extern "C-unwind" fn(*mut u8, *mut u8, *mut u8) -> *mut u8;
type MakeFn = extern "C-unwind" fn(*mut u8, *const u8, *const usize, u32) -> *mut u8;
type OnClickFn =
    extern "C-unwind" fn(*mut u8, *mut u8, *const FileKey, *const ClickVtable) -> *mut u8;
type Translate =
    extern "C-unwind" fn(*mut usize, *const u8, usize, u64, *const MessageDefault) -> *mut u8;

extern "C" fn keep(_: *const FileKey) {}

static CLICK_VTABLE: ClickVtable = ClickVtable {
    drop: keep,
    size: 0,
    align: 1,
    call_once: clicked,
    call_mut: clicked,
    call: clicked,
};
static ID_NAME: &str = "vibecord-file-name";
static KIT: OnceLock<Option<Kit>> = OnceLock::new();
static TILE_ORIGINAL: AtomicUsize = AtomicUsize::new(0);
static CHILD_ORIGINAL: AtomicUsize = AtomicUsize::new(0);
static TILE_TRACKED: AtomicBool = AtomicBool::new(false);
static REFRESHING: AtomicBool = AtomicBool::new(false);
static MARKS: Mutex<Marks> = Mutex::new(Marks {
    fetched: None,
    by_default: None,
    files: Vec::new(),
});
static FILES: Mutex<Vec<&'static FileKey>> = Mutex::new(Vec::new());

thread_local! {
    static CURRENT_TILE: Cell<usize> = const { Cell::new(0) };
}

fn is_slot_call(instruction: &Instruction) -> bool {
    instruction.mnemonic() == Mnemonic::Call && instruction.is_ip_rel_memory_operand()
}

fn slot_of(instruction: &Instruction) -> Option<usize> {
    is_slot_call(instruction).then(|| instruction.ip_rel_memory_address() as usize)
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

pub fn string_fields(clone: &[Instruction]) -> Option<(usize, usize)> {
    let loads: Vec<(usize, &Instruction)> = clone
        .iter()
        .enumerate()
        .filter(|(_, instruction)| reads_field(instruction, Register::RSI).is_some())
        .take(2)
        .collect();
    let [(first_at, first), (_, second)] = loads[..] else {
        return None;
    };

    let tested = clone.get(first_at + 1).is_some_and(|test| {
        test.mnemonic() == Mnemonic::Test
            && test.op0_register() == first.op0_register()
            && test.op1_register() == first.op0_register()
    });
    let first_field = reads_field(first, Register::RSI)?;
    let second_field = reads_field(second, Register::RSI)?;

    tested.then_some((second_field, first_field))
}

pub fn upload_fields(
    before: &[Instruction],
    after: &[Instruction],
    names: impl Fn(usize, &[u8]) -> bool,
) -> Option<SerializerFields> {
    let clone_at = before.iter().rposition(is_slot_call)?;
    let name_lea_at = before[..clone_at].iter().rposition(|instruction| {
        instruction.mnemonic() == Mnemonic::Lea
            && instruction.op0_register() == Register::RSI
            && !instruction.is_ip_rel_memory_operand()
            && instruction.memory_base() != Register::RSP
            && instruction.memory_index() == Register::None
    })?;
    let name_lea = before[name_lea_at];
    let base = name_lea.memory_base();

    let named = before[..name_lea_at]
        .iter()
        .filter_map(rip_lea_target)
        .any(|target| names(target, FILENAME_KEY));
    let anchored = after
        .first()
        .and_then(rip_lea_target)
        .is_some_and(|target| names(target, FILE_SIZE_KEY));

    if !named || !anchored || !is_callee_saved(base) {
        return None;
    }

    let size = after
        .iter()
        .skip(1)
        .take(SIZE_READ_WITHIN)
        .find_map(|instruction| reads_field(instruction, base))?;
    let clipped = after
        .iter()
        .filter_map(rip_lea_target)
        .any(|target| names(target, IS_CLIP_KEY));

    clipped.then_some(SerializerFields {
        name: name_lea.memory_displacement64() as usize,
        size,
        clone_call: before[clone_at].ip() as usize,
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

fn is_hash_load(instruction: &Instruction) -> bool {
    instruction.mnemonic() == Mnemonic::Mov
        && instruction.op0_register() == Register::RCX
        && instruction.op1_kind() == OpKind::Immediate64
}

fn is_icon_load(instruction: &Instruction) -> bool {
    instruction.mnemonic() == Mnemonic::Mov
        && instruction.op0_register() == Register::ECX
        && instruction.op1_kind() == OpKind::Immediate32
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
    let target = |at: usize| slot_of(&after[at]).and_then(&target_of);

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

fn make_call(
    after: &[Instruction],
    target_of: impl Fn(usize) -> Option<usize>,
    on_click: usize,
) -> Option<usize> {
    let slot_calls: Vec<usize> = (0..after.len())
        .filter(|&at| is_slot_call(&after[at]))
        .collect();

    slot_calls.windows(2).find_map(|pair| {
        let [make_at, next_at] = *pair else {
            return None;
        };

        let loads_icon = preceded_by(after, make_at, ICON_BEFORE_CALL, is_icon_load);
        let then_clicks = slot_of(&after[next_at]).and_then(&target_of) == Some(on_click);

        (loads_icon && then_clicks)
            .then(|| slot_of(&after[make_at]).and_then(&target_of))
            .flatten()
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
    read_usize(image, slot).filter(|&target| image.is_code(target))
}

fn has_shape(image: &MainImage, start: usize, shape: &Pattern) -> bool {
    image
        .code(start, shape.len())
        .is_some_and(|code| shape.find_from(code, 0) == Some(0))
}

fn function_body(image: &MainImage, start: usize, reach: usize) -> Vec<Instruction> {
    image
        .code(start, reach)
        .map(|code| until_return(decode(code, start)))
        .unwrap_or_default()
}

fn upload_layout(image: &MainImage) -> Option<UploadLayout> {
    let sites = image.lea_references(&image.find_data(FILE_SIZE_KEY));

    agreed(sites.into_iter().filter_map(|site| {
        let before = synced_before(image, site, SERIALIZER_BACK)?;
        let after = decode(image.code(site, SERIALIZER_AHEAD)?, site);

        let fields = upload_fields(&before, &after, |address, name| named(image, address, name))?;

        let clone_slot = before
            .iter()
            .find(|instruction| instruction.ip() as usize == fields.clone_call)
            .and_then(slot_of)?;
        let clone = slot_target(image, clone_slot)?;
        let (name_ptr, name_len) = string_fields(&decode(image.code(clone, CLONE_DECODE)?, clone))?;

        Some(UploadLayout {
            name: fields.name,
            name_ptr,
            name_len,
            size: fields.size,
        })
    }))
}

fn only<T: Copy>(found: Vec<T>) -> Option<T> {
    match found[..] {
        [one] => Some(one),
        _ => None,
    }
}

fn tile_function(image: &MainImage, layout: &UploadLayout) -> Option<(usize, Vec<Instruction>)> {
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

    match <[_; 1]>::try_from(found) {
        Ok([one]) => Some(one),
        Err(_) => None,
    }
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
        let Some(wrapper_slot) = slot_of(call) else {
            continue;
        };
        let Some(wrapper) = slot_target(image, wrapper_slot) else {
            continue;
        };

        for inner in function_body(image, wrapper, WRAPPER_DECODE)
            .iter()
            .filter(|instruction| is_slot_call(instruction))
        {
            let Some(actions_slot) = slot_of(inner) else {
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

fn make_function(image: &MainImage, on_click: usize) -> Option<usize> {
    let shape = MAKE_SHAPE.parse::<Pattern>().ok()?;
    let sites = image.lea_references(&image.find_data(TILE_MODIFY));

    agreed(sites.into_iter().filter_map(|site| {
        let after = decode(image.code(site, MODIFY_DECODE)?, site);

        make_call(&after, |slot| slot_target(image, slot), on_click)
    }))
    .filter(|&make| has_shape(image, make, &shape))
}

fn bar_fits(image: &MainImage, child: usize) -> bool {
    image
        .code(child + CHILD_BAR_SIZE_AT, 4)
        .and_then(|bytes| bytes.try_into().ok())
        .map(u32::from_le_bytes)
        .is_some_and(|size| (size as usize) <= SCRATCH_BYTES)
}

fn resolve(image: &MainImage) -> Option<Kit> {
    let on_click_shape = ON_CLICK_SHAPE.parse::<Pattern>().ok()?;
    let child_shape = CHILD_SHAPE.parse::<Pattern>().ok()?;

    let layout = upload_layout(image)?;
    let (tile, body) = tile_function(image, &layout)?;
    let chain = actions_chain(image, &body)?;

    let mut around = synced_before(image, chain.remove_site, ID_STORES_BACK)?;

    let lea_at = around.len();

    around.extend(decode(
        image.code(chain.remove_site, REMOVE_DECODE)?,
        chain.remove_site,
    ));

    let id = id_layout(&around, lea_at, TILE_REMOVE.len())?;
    let calls = remove_calls(
        &around[lea_at..],
        |slot| slot_target(image, slot),
        |called| has_shape(image, called, &on_click_shape),
        |called| has_shape(image, called, &child_shape) && bar_fits(image, called),
    )?;

    if chain.remove_site >= calls.child_site || calls.child_site - chain.actions >= ACTIONS_REACH {
        return None;
    }

    let make = make_function(image, calls.on_click)?;
    let names = icon_names(image)?;

    Some(Kit {
        tile,
        layout,
        id,
        calls,
        make,
        anonymised_icon: icon_index(names, ANONYMISED_ICON)?,
        own_name_icon: icon_index(names, OWN_NAME_ICON)?,
    })
}

fn kit(image: &MainImage) -> Option<&'static Kit> {
    KIT.get_or_init(|| resolve(image)).as_ref()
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

fn by_default(marks: &Marks) -> bool {
    marks
        .by_default
        .unwrap_or_else(|| plugin_switches::is_switched_on(PLUGIN, BY_DEFAULT))
}

fn anonymises(file: &FileKey) -> bool {
    let marks = MARKS.lock();

    marks
        .files
        .iter()
        .find(|marked| marked.file == *file)
        .map_or_else(|| by_default(&marks), |marked| marked.anonymise)
}

fn parse_marks(answer: &Value) -> Option<(bool, Vec<Marked>)> {
    let by_default = answer.get(BY_DEFAULT)?.as_bool()?;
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

    Some((by_default, files))
}

fn fetch_marks() {
    let answer =
        Client::from_env(QUERY_TIMEOUT).and_then(|mut client| client.query(PLUGIN, MARKS_QUESTION));
    let mut marks = MARKS.lock();

    marks.fetched = Some(Instant::now());

    match answer.as_ref().ok().and_then(parse_marks) {
        Some((by_default, files)) => {
            marks.by_default = Some(by_default);
            marks.files = files;
        }

        None => {
            marks.by_default = None;
            marks.files.clear();
        }
    }
}

fn refresh_marks_when_stale() {
    let stale = MARKS
        .lock()
        .fetched
        .is_none_or(|fetched| fetched.elapsed() >= MARKS_FRESH);

    if !stale || REFRESHING.swap(true, Ordering::AcqRel) {
        return;
    }

    let spawned = std::thread::Builder::new()
        .name("vibecord-file-names".to_owned())
        .spawn(|| {
            let _ = catch_unwind(fetch_marks);

            REFRESHING.store(false, Ordering::Release);
        });

    if spawned.is_err() {
        REFRESHING.store(false, Ordering::Release);
    }
}

fn learn(file: &FileKey, anonymise: bool) {
    let mut marks = MARKS.lock();

    let default = by_default(&marks);

    marks.files.retain(|marked| marked.file != *file);

    if anonymise != default {
        marks.files.push(Marked {
            file: file.clone(),
            anonymise,
        });
    }
}

fn switch(file: &FileKey) {
    let anonymise = !anonymises(file);
    let input = json!({
        "filename": file.filename,
        "file_size": file.file_size,
        "anonymise": anonymise,
    });

    let answer = Client::from_env(CONTROL_TIMEOUT)
        .and_then(|mut client| client.control(PLUGIN, FILE_CONTROL, input));

    match answer {
        Ok(answer) => match answer.get("anonymise").and_then(Value::as_bool) {
            Some(anonymise) => learn(file, anonymise),
            None => warn!("the control socket answered a file name switch without its state"),
        },
        Err(error) => warn!(%error, "switching a file's name from the message box failed"),
    }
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
    if !plugin_switches::is_on(PLUGIN) {
        return false;
    }

    refresh_marks_when_stale();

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
    function::<MakeFn>(kit.make)(made.at(), id.as_ptr(), label.as_ptr(), u32::from(icon));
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
    let original = function::<TileFn>(TILE_ORIGINAL.load(Ordering::Acquire));
    let _drawing = Drawing::enter(item as usize);

    original(out, item, third, fourth, fifth, sixth, seventh, eighth)
}

extern "C-unwind" fn child_detour(out: *mut u8, bar: *mut u8, remove: *mut u8) -> *mut u8 {
    let original = function::<ChildFn>(CHILD_ORIGINAL.load(Ordering::Acquire));
    let item = CURRENT_TILE.with(Cell::get);

    if let Some(Some(kit)) = KIT.get()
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
        "upload-tile"
    }

    fn summary(&self) -> &'static str {
        "remembers which file a message box attachment tile draws, for its name switch (Anonymise \
         File Names)"
    }

    fn locate(&self, image: &MainImage) -> Located {
        kit(image).map_or(Located::NotFound, |kit| Located::At(kit.tile))
    }

    unsafe fn install(&self, target: *mut u8) -> Result<InlineHook, HookError> {
        let installed = unsafe {
            InlineHook::install_with(target, tile_detour as *const u8, |trampoline| {
                TILE_ORIGINAL.store(trampoline as usize, Ordering::Release);
            })
        }?;

        TILE_TRACKED.store(true, Ordering::Release);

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

    fn locate(&self, image: &MainImage) -> Located {
        kit(image).map_or(Located::NotFound, |kit| Located::At(kit.calls.child_site))
    }

    unsafe fn install(&self, target: *mut u8) -> Result<InlineHook, HookError> {
        let Some(Some(kit)) = KIT.get() else {
            return Err(HookError::Unresolved { ip: target as u64 });
        };

        if !TILE_TRACKED.load(Ordering::Acquire) {
            return Err(HookError::Unresolved { ip: target as u64 });
        }

        CHILD_ORIGINAL.store(kit.calls.child, Ordering::Release);

        let installed = unsafe { InlineHook::redirect_call(target, child_detour as *const u8) }?;

        plugin_switches::refresh_in_background();

        Ok(installed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CLONE_AT: usize = 0x17f07480;
    const CLONE: &str = "55 48 89 e5 41 57 41 56 41 54 53 49 89 fe 48 8b 5e 10 48 85 db 74 31 4c 8b 66 08 ff \
         15 af 60 9e 00";
    const SERIALIZER_AT: usize = 0x1667bef6;
    const SERIALIZER: &str = "48 8d 35 b3 fc 27 eb 48 8d 7c 24 08 6a 08 5a e8 10 87 45 f4 49 8d b6 e8 01 00 00 48 \
         8d 7c 24 20 ff 15 e4 24 27 02 49 bf 03 00 00 00 00 00 00 80 48 8d 7c 24 20 48 8b 47 \
         10 48 8d 8c 24 b0 00 00 00 48 89 41 18 0f 10 07 0f 11 41 08 4c 89 39 48 8d 74 24 68 \
         48 8d 54 24 08 e8 de 22 5e f4 48 8d 7c 24 20 e8 9c 6a fc ff 48 8d 35 99 df fa ef 48 \
         8d 7c 24 08 6a 09 5a e8 a8 86 45 f4 48 8d 8c 24 b0 00 00 00 48 83 61 08 00 49 8b 86 \
         88 03 00 00 48 89 41 10 49 8d 47 ff 48 89 01 48 8d 7c 24 20 48 8d 74 24 68 48 8d 54 \
         24 08 e8 8d 22 5e f4 48 8d 7c 24 20 e8 4b 6a fc ff 48 8d 35 a3 e5 70 ef 48 8d 7c 24 \
         08 6a 07 5a e8 57 86 45 f4";
    const MAKE_AT: usize = 0xf424a94;
    const MAKE: &str = "48 89 f8 48 8b 7a 10 48 89 78 38 0f 10 02 0f 11 40 28 0f 10 06 0f 10 4e 10 0f 11 00 \
         0f 11 48 10 48 8b 56 20 48 89 50 20 66 89 48 50 66 83 60 52 00 48 83 60 40 00 c3";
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
    const MODIFY_CALLED_AT: usize = 0xcc2c24d;
    const MODIFY_CALLED: &str = "48 8d 05 94 b4 e7 f4 48 89 44 24 40 48 c7 44 24 48 0b 00 00 00 4c 89 6c 24 30 c6 44 \
         24 28 05 45 84 ff 74 4b 48 8d 05 a7 b4 e7 f4 4c 8d 84 24 60 01 00 00 49 89 00 49 c7 \
         40 08 09 00 00 00 49 c7 40 10 01 00 00 00 49 83 60 18 00 48 8d 35 61 6f cf f4 48 8d \
         bc 24 d8 00 00 00 6a 20 5a 48 b9 57 c6 25 17 b9 35 d1 ea ff 15 96 19 cc 0b eb 49 48 \
         8d 05 30 b4 e7 f4 4c 8d 84 24 60 01 00 00 49 89 00 49 c7 40 08 11 00 00 00 49 c7 40 \
         10 01 00 00 00 49 83 60 18 00 48 8d 35 1a b4 e7 f4 48 8d bc 24 d8 00 00 00 6a 1b 5a \
         48 b9 63 cb a3 aa bf 4c e6 3e ff 15 4b 19 cc 0b 48 8d bc 24 60 01 00 00 48 8d 74 24 \
         28 48 8d 94 24 d8 00 00 00 b9 e5 01 00 00 ff 15 53 ab d6 0b 48 8d 7c 24 28 48 8d b4 \
         24 60 01 00 00 48 89 da 4c 89 f1 ff 15 42 ab d6 0b";
    const MODIFY_INLINED_AT: usize = 0xf5e86a3;
    const MODIFY_INLINED: &str = "48 8d 05 3e f0 4b f2 48 89 44 24 48 48 c7 44 24 50 0b 00 00 00 4c 89 64 24 38 c6 44 \
         24 30 05 45 84 ed 74 4b 48 8d 05 51 f0 4b f2 4c 8d 84 24 70 01 00 00 49 89 00 49 c7 \
         40 08 09 00 00 00 49 c7 40 10 01 00 00 00 49 83 60 18 00 48 8d 35 0b ab 33 f2 48 8d \
         bc 24 e8 00 00 00 6a 20 5a 48 b9 57 c6 25 17 b9 35 d1 ea ff 15 40 55 30 09 eb 49 48 \
         8d 05 da ef 4b f2 4c 8d 84 24 70 01 00 00 49 89 00 49 c7 40 08 11 00 00 00 49 c7 40 \
         10 01 00 00 00 49 83 60 18 00 48 8d 35 c4 ef 4b f2 48 8d bc 24 e8 00 00 00 6a 1b 5a \
         48 b9 63 cb a3 aa bf 4c e6 3e ff 15 f5 54 30 09 48 8b 54 24 28 48 8b 84 24 f8 00 00 \
         00 48 8d b4 24 70 01 00 00 48 89 46 38 0f 10 84 24 e8 00 00 00 0f 11 46 28 48 8d 7c \
         24 30 0f 10 07 0f 10 4f 10 0f 29 06 0f 29 4e 10 48 8b 47 20 48 89 46 20 c7 46 50 e5 \
         01 00 00 48 83 66 40 00 4c 89 f1 ff 15 d0 e6 3a 09";
    const FILE_SIZE_LEA_AT: usize = 0x1667_bf5e;
    const REMOVE_LEA_AT: usize = 0xf5e_87f0;
    const TRANSLATE_SLOT: usize = 0x188e_dc50;
    const MAKE_SLOT: usize = 0x1899_6e78;
    const ON_CLICK_SLOT: usize = 0x1899_6e80;
    const CHILD_SLOT: usize = 0x1898_7318;
    const TRANSLATE: usize = 0x1335_e700;
    const MAKE_AT_SLOT: usize = MAKE_AT;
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
        let known: &[(usize, &[u8])] = &[
            (0x18f_bbb0, FILENAME_KEY),
            (0x662_9efe, FILE_SIZE_KEY),
            (0x5d8_a559, IS_CLIP_KEY),
        ];

        known.contains(&(address, name))
    }

    fn slots(slot: usize) -> Option<usize> {
        match slot {
            TRANSLATE_SLOT => Some(TRANSLATE),
            MAKE_SLOT => Some(MAKE_AT_SLOT),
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
    fn the_string_clone_reads_the_length_before_the_pointer() {
        assert_eq!(string_fields(&code(CLONE_AT, CLONE)), Some((8, 0x10)));
        assert_eq!(string_fields(&code(CLONE_AT, &CLONE[..30])), None);
    }

    #[test]
    fn the_upload_serializer_names_the_file_name_and_size_fields() {
        let (before, after) = split_at_ip(code(SERIALIZER_AT, SERIALIZER), FILE_SIZE_LEA_AT);

        let fields = upload_fields(&before, &after, known_names);
        let without_clip = upload_fields(&before, &after, |address, name| {
            name != IS_CLIP_KEY && known_names(address, name)
        });
        let unnamed = upload_fields(&before, &after, |address, name| {
            name != FILENAME_KEY && known_names(address, name)
        });

        assert_eq!(
            fields,
            Some(SerializerFields {
                name: 0x1e8,
                size: 0x388,
                clone_call: 0x1667_bf16,
            })
        );
        assert_eq!(without_clip, None);
        assert_eq!(unnamed, None);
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
    fn make_is_the_call_given_an_icon_before_the_click_setter() {
        let called = code(MODIFY_CALLED_AT, MODIFY_CALLED);
        let inlined = code(MODIFY_INLINED_AT, MODIFY_INLINED);

        assert_eq!(make_call(&called, slots, ON_CLICK_AT), Some(MAKE_AT));
        assert_eq!(make_call(&called, slots, CHILD_AT), None);
        assert_eq!(make_call(&inlined, slots, ON_CLICK_AT), None);
    }

    #[test]
    fn the_button_functions_have_the_shapes_their_layout_comes_from() {
        let shaped = |shape: &str, hex: &str| {
            shape.parse::<Pattern>().unwrap().find_from(&bytes(hex), 0) == Some(0)
        };
        let child = bytes(CHILD);

        assert!(shaped(MAKE_SHAPE, MAKE));
        assert!(shaped(ON_CLICK_SHAPE, ON_CLICK));
        assert!(shaped(CHILD_SHAPE, CHILD));
        assert!(!shaped(MAKE_SHAPE, ON_CLICK));
        assert!(!shaped(CHILD_SHAPE, ON_CLICK));
        assert_eq!(
            u32::from_le_bytes(
                child[CHILD_BAR_SIZE_AT..CHILD_BAR_SIZE_AT + 4]
                    .try_into()
                    .unwrap()
            ),
            0x2c8
        );
        assert!(child.len() >= CHILD_SHAPE.parse::<Pattern>().unwrap().len());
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
            Some((
                false,
                vec![Marked {
                    file: FileKey {
                        filename: "a.png".to_owned(),
                        file_size: 3,
                    },
                    anonymise: true,
                }]
            ))
        );
        assert_eq!(parse_marks(&Value::Null), None);
    }
}
