use std::{
    collections::BTreeMap,
    ffi::c_void,
    panic::{AssertUnwindSafe, catch_unwind},
    sync::OnceLock,
};

use iced_x86::{Instruction, Mnemonic, OpKind, Register};
use vibecord_control::{Request, known::read_all};

use super::{
    asm::{
        InlinePush, WORD, decode_at, decode_following, decode_up_to, direct_call_target,
        general_register, inline_push, offset_from, push_inline, read_word, slot_call_target,
    },
    control_feed::fire,
    ffi::{ClickVtable, Original, Scratch, Shared, function, leaked_handler},
    frames::remember_main_window,
    kits::{KitId, Kits},
    plugin_switches,
    rail_focus::{self, RailFocus},
    settings_icon::{icon_index, icon_names},
    settings_view::{self, MessageDefault, message_hash, static_default},
};
use crate::{
    hook::{HookError, InlineHook},
    image::{Located, MainImage},
    parts::Part,
    registry::{Found, Hook, Need},
};

const HOME_FACE: &[u8] = b"home-face";
const ITEMS_DECODE: usize = 0x100;
const HOME_KIND: u32 = 0;
const DOWNLOAD_KEY: &[u8] = b"DOWNLOAD_APPS";
const DOWNLOAD_REACH: usize = 0x200;
const DOWNLOAD_DECODE: usize = 0x200;
const TILE_STACK_ARGUMENTS: usize = 3;
const HANDLER_STACK_ARGUMENTS: usize = 2;
const STATE_WORDS: usize = 4;
const HANDLER_STATE_WORDS: usize = 3;
const HANDLER_BYTES: usize = 2 * WORD;
const EXIT_DECODE: usize = 24;
const ID_CALL_DECODE: usize = 0x60;
const ID_FN_DECODE: usize = 0x30;
const MAX_VTABLE_ALIGN: usize = 16;
const MAX_TILE_ID_LEN: usize = 64;
const ARGUMENT_REGISTERS: [Register; 6] = [
    Register::RDI,
    Register::RSI,
    Register::RDX,
    Register::RCX,
    Register::R8,
    Register::R9,
];
const CALL_CLOBBERED: [Register; 9] = [
    Register::RAX,
    Register::RCX,
    Register::RDX,
    Register::RSI,
    Register::RDI,
    Register::R8,
    Register::R9,
    Register::R10,
    Register::R11,
];
const MODEL: Register = Register::RSI;
const WINDOW: Register = Register::R8;
const CONTEXT: Register = Register::R9;
const BUTTON_ID: &str = "rail-vibecord-read-all";
const LABEL_KEY: &str = "VIBECORD_RAIL_READ_ALL";
const LABEL_TEXT: &str = "Read All";
const ICON: &str = "DoubleCheckmark";
const ELEMENT_BYTES: usize = 32;
const LABEL_WORDS: usize = 9;
const HANDLER_LABEL_WORDS: usize = 7;
const GAP_UNDER_HOME_REMS: f32 = 0.5;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StateWord {
    Unselected,
    Window,
    ModelField(usize),
    ModelSlot,
    Model,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DownloadPath {
    Interactivity {
        tile: usize,
        state: [StateWord; STATE_WORDS],
        interactivity: usize,
        handlers: InlinePush,
        into_any: usize,
    },
    Handler {
        tile: usize,
        state: [StateWord; HANDLER_STATE_WORDS],
        kind: u8,
        id_of: Option<usize>,
        into_any: usize,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RailItems {
    pub len: usize,
    pub ptr: usize,
    pub stride: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RailButton {
    pub rail_item: usize,
    pub items: RailItems,
    pub path: DownloadPath,
    pub icon: u16,
    pub focus: Option<RailFocus>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Value {
    Argument(Register),
    ArgumentPlus(Register, usize),
    Stack(i64),
    Rip(usize),
    Immediate(u32),
    Byte,
    Unknown,
}

#[repr(C)]
struct TileIdParts {
    ptr: *const u8,
    len: usize,
}

struct Frame {
    registers: BTreeMap<Register, Value>,
    stack: BTreeMap<i64, Value>,
    depth: i64,
    lost: bool,
}

type RailItemFn = extern "C-unwind" fn(
    *mut u8,
    *mut u8,
    usize,
    usize,
    usize,
    usize,
    *mut c_void,
    *mut c_void,
) -> *mut u8;
type TileFn = extern "C-unwind" fn(
    *mut u8,
    *const usize,
    *const u8,
    usize,
    *const u8,
    usize,
    usize,
    *const usize,
    *mut c_void,
) -> *mut u8;
type HandlerTileFn = extern "C-unwind" fn(
    *mut u8,
    *const usize,
    u32,
    u32,
    *const usize,
    *const usize,
    *const ClickVtable,
    *mut c_void,
) -> *mut u8;
type TileIdFn = extern "C-unwind" fn(u32) -> TileIdParts;
type InteractivityFn = extern "C-unwind" fn(*mut u8) -> *mut u8;
type Restyle = extern "C-unwind" fn(*mut u8, *mut u8) -> *mut u8;
type Make = extern "C-unwind" fn(*mut u8, *const c_void) -> *mut u8;
type Combine = extern "C-unwind" fn(*mut u8, *mut u8, *mut u8) -> *mut u8;
type Translate =
    extern "C-unwind" fn(*mut u8, *const u8, usize, u64, *const MessageDefault) -> *mut u8;

static CLICK_VTABLE: ClickVtable = ClickVtable::new(clicked);
static ZERO_SIZED_VTABLE: ClickVtable = ClickVtable::zero_sized(clicked);
static ZERO_SIZED_DATA: usize = 0;
static NOT_SELECTED: u8 = 0;
static BUTTON: OnceLock<RailButton> = OnceLock::new();
static RAIL_ITEM_ORIGINAL: Original<RailItemFn> = Original::new();
static HANDLER: OnceLock<usize> = OnceLock::new();

fn full_register(register: Register) -> Register {
    general_register(register).map_or(register, |(full, _)| full)
}

fn width(register: Register) -> usize {
    general_register(register).map_or(0, |(_, width)| width)
}

impl Frame {
    fn entered() -> Self {
        Self {
            registers: ARGUMENT_REGISTERS
                .iter()
                .map(|&register| (register, Value::Argument(register)))
                .collect(),
            stack: BTreeMap::new(),
            depth: 0,
            lost: false,
        }
    }

    fn value(&self, register: Register) -> Value {
        self.registers
            .get(&full_register(register))
            .copied()
            .unwrap_or(Value::Unknown)
    }

    fn set(&mut self, register: Register, value: Value) {
        self.registers.insert(full_register(register), value);
    }

    fn stack_slot(&self, instruction: &Instruction) -> Option<i64> {
        if let Some(offset) = offset_from(instruction, Register::RSP) {
            return Some(self.depth + i64::try_from(offset).ok()?);
        }

        let Value::Stack(at) = self.value(instruction.memory_base()) else {
            return None;
        };

        (instruction.memory_index() == Register::None)
            .then_some(at + instruction.memory_displacement64() as i64)
    }

    fn step(&mut self, instruction: &Instruction) {
        let target = instruction.op0_register();
        let register_source =
            (instruction.op1_kind() == OpKind::Register).then(|| instruction.op1_register());

        match instruction.mnemonic() {
            Mnemonic::Push => self.depth -= WORD as i64,

            Mnemonic::Pop => {
                self.depth += WORD as i64;
                self.set(target, Value::Unknown);
            }

            Mnemonic::Sub | Mnemonic::Add if target == Register::RSP => {
                let amount = match instruction.op1_kind() {
                    OpKind::Immediate8to64 | OpKind::Immediate32to64 => {
                        instruction.immediate(1) as i64
                    }

                    _ => {
                        self.lost = true;
                        0
                    }
                };

                self.depth += if instruction.mnemonic() == Mnemonic::Sub {
                    -amount
                } else {
                    amount
                };
            }

            Mnemonic::Call => {
                for register in CALL_CLOBBERED {
                    self.set(register, Value::Unknown);
                }
            }

            Mnemonic::Lea => {
                let value = if instruction.is_ip_rel_memory_operand() {
                    Value::Rip(instruction.ip_rel_memory_address() as usize)
                } else {
                    match (
                        self.stack_slot(instruction),
                        self.value(instruction.memory_base()),
                    ) {
                        (Some(at), _) => Value::Stack(at),

                        (None, Value::Argument(argument))
                            if instruction.memory_index() == Register::None =>
                        {
                            usize::try_from(instruction.memory_displacement64() as i64)
                                .map_or(Value::Unknown, |offset| {
                                    Value::ArgumentPlus(argument, offset)
                                })
                        }

                        _ => Value::Unknown,
                    }
                };

                self.set(target, value);
            }

            Mnemonic::Mov if instruction.op0_kind() == OpKind::Memory => {
                let (Some(at), Some(source)) = (self.stack_slot(instruction), register_source)
                else {
                    return;
                };

                let value = match width(source) {
                    WORD => self.value(source),
                    1 => Value::Byte,
                    _ => Value::Unknown,
                };

                self.stack.insert(at, value);
            }

            Mnemonic::Mov
                if instruction.op0_kind() == OpKind::Register
                    && width(target) == WORD
                    && register_source.is_some_and(|source| width(source) == WORD) =>
            {
                let value = register_source.map_or(Value::Unknown, |source| self.value(source));

                self.set(target, value);
            }

            Mnemonic::Mov
                if instruction.op0_kind() == OpKind::Register
                    && matches!(
                        instruction.op1_kind(),
                        OpKind::Immediate32 | OpKind::Immediate8 | OpKind::Immediate32to64
                    ) =>
            {
                let value = instruction
                    .try_immediate(1)
                    .ok()
                    .and_then(|value| u32::try_from(value).ok())
                    .map_or(Value::Unknown, Value::Immediate);

                self.set(target, value);
            }

            _ if instruction.op0_kind() == OpKind::Register => self.set(target, Value::Unknown),
            _ => {}
        }
    }

    fn state_word(&self, at: i64, allow_direct_model: bool) -> Option<StateWord> {
        match self.stack.get(&at)? {
            Value::Argument(WINDOW) => Some(StateWord::Window),
            Value::Argument(MODEL) if allow_direct_model => Some(StateWord::Model),
            Value::ArgumentPlus(MODEL, offset) => Some(StateWord::ModelField(*offset)),
            Value::Stack(slot) => match self.stack.get(slot)? {
                Value::Argument(MODEL) => Some(StateWord::ModelSlot),
                Value::Byte => Some(StateWord::Unselected),
                _ => None,
            },
            _ => None,
        }
    }
}

fn is_direct_call(instruction: &Instruction) -> bool {
    instruction.mnemonic() == Mnemonic::Call && instruction.op0_kind() == OpKind::NearBranch64
}

fn rail_item(image: &MainImage) -> Option<usize> {
    let sites = image.lea_references(&image.find_data(HOME_FACE));

    match &image.functions_holding(&sites)[..] {
        [function] => Some(function.start),
        _ => None,
    }
}

pub fn items_in(instructions: &[Instruction]) -> Option<RailItems> {
    let mut models = vec![MODEL];

    let compare_at = instructions
        .iter()
        .enumerate()
        .position(|(at, instruction)| {
            if instruction.mnemonic() == Mnemonic::Mov
                && instruction.op1_kind() == OpKind::Register
                && instruction.op1_register() == MODEL
            {
                models.push(instruction.op0_register());
            }

            instruction.mnemonic() == Mnemonic::Cmp
                && instruction.op0_register() == Register::RDX
                && instruction.op1_kind() == OpKind::Memory
                && models.contains(&instruction.memory_base())
                && instructions
                    .get(at + 1)
                    .is_some_and(|next| next.mnemonic() == Mnemonic::Jae)
        })?;
    let compare = &instructions[compare_at];
    let len = offset_from(compare, compare.memory_base())?;
    let after = &instructions[compare_at + 1..];

    let ptr = after.iter().find_map(|instruction| {
        if instruction.mnemonic() == Mnemonic::Mov
            && instruction.op1_kind() == OpKind::Register
            && instruction.op1_register() == MODEL
        {
            models.push(instruction.op0_register());
        }

        (instruction.mnemonic() == Mnemonic::Mov
            && instruction.op0_kind() == OpKind::Register
            && instruction.op1_kind() == OpKind::Memory
            && models.contains(&instruction.memory_base()))
        .then(|| offset_from(instruction, instruction.memory_base()))
        .flatten()
        .filter(|&ptr| ptr != len)
    })?;
    let shift = after.iter().find(|instruction| {
        instruction.mnemonic() == Mnemonic::Shl && instruction.op1_kind() == OpKind::Immediate8
    })?;

    Some(RailItems {
        len,
        ptr,
        stride: 1 << shift.immediate8(),
    })
}

fn prologue_end(before: &[Instruction]) -> Option<usize> {
    before.iter().enumerate().rposition(|(at, instruction)| {
        instruction.mnemonic() == Mnemonic::Sub
            && instruction.op0_register() == Register::RSP
            && at
                .checked_sub(1)
                .is_some_and(|push| before[push].mnemonic() == Mnemonic::Push)
    })
}

fn tile_call(after: &[Instruction], stack_arguments: usize) -> Option<usize> {
    let at = after.iter().position(is_direct_call)?;
    let pushes = after.get(at.checked_sub(stack_arguments)?..at)?;

    pushes
        .iter()
        .all(|instruction| instruction.mnemonic() == Mnemonic::Push)
        .then_some(at)
}

struct TileCall {
    at: usize,
    state: [StateWord; STATE_WORDS],
    out: i64,
    frame: Frame,
}

fn tile_call_in(before: &[Instruction], after: &[Instruction]) -> Option<TileCall> {
    let body = &before[prologue_end(before)? + 1..];
    let at = tile_call(after, TILE_STACK_ARGUMENTS)?;

    let mut frame = Frame::entered();

    for instruction in body.iter().chain(&after[..at]) {
        frame.step(instruction);
    }

    let (Value::Stack(state_at), Value::Stack(out)) =
        (frame.value(Register::RSI), frame.value(Register::RDI))
    else {
        return None;
    };

    if frame.lost {
        return None;
    }

    let mut state = [StateWord::Unselected; STATE_WORDS];

    for (index, word) in state.iter_mut().enumerate() {
        *word = frame.state_word(state_at + (index * WORD) as i64, false)?;
    }

    Some(TileCall {
        at,
        state,
        out,
        frame,
    })
}

struct HandlerTileCall {
    at: usize,
    state: [StateWord; HANDLER_STATE_WORDS],
    kind: u8,
    vtable: usize,
}

fn pushed_value(frame: &Frame, push: &Instruction) -> Option<Value> {
    (push.mnemonic() == Mnemonic::Push && push.op0_kind() == OpKind::Register)
        .then(|| frame.value(push.op0_register()))
}

fn handler_tile_call_in(before: &[Instruction], after: &[Instruction]) -> Option<HandlerTileCall> {
    let body = &before[prologue_end(before)? + 1..];
    let at = tile_call(after, HANDLER_STACK_ARGUMENTS)?;

    let mut frame = Frame::entered();

    for instruction in body.iter().chain(&after[..at]) {
        frame.step(instruction);
    }

    if frame.lost {
        return None;
    }

    let (Value::Stack(_out), Value::Stack(state_at), Value::Immediate(kind), Value::Stack(_label)) = (
        frame.value(Register::RDI),
        frame.value(Register::RSI),
        frame.value(Register::RDX),
        frame.value(Register::R8),
    ) else {
        return None;
    };

    let (Some(Value::Argument(CONTEXT)), Some(Value::Rip(vtable))) = (
        pushed_value(&frame, &after[at - 2]),
        pushed_value(&frame, &after[at - 1]),
    ) else {
        return None;
    };

    let mut state = [StateWord::Unselected; HANDLER_STATE_WORDS];

    for (index, word) in state.iter_mut().enumerate() {
        *word = frame.state_word(state_at + (index * WORD) as i64, true)?;
    }

    Some(HandlerTileCall {
        at,
        state,
        kind: u8::try_from(kind).ok()?,
        vtable,
    })
}

fn looks_like_click_vtable(image: &MainImage, address: usize) -> bool {
    let Some(size) = read_word(image, address + WORD) else {
        return false;
    };
    let Some(align) = read_word(image, address + 2 * WORD) else {
        return false;
    };

    let valid_layout =
        align.is_power_of_two() && align <= MAX_VTABLE_ALIGN && size.is_multiple_of(align);
    let methods_are_code = [3, 4, 5].into_iter().all(|slot| {
        read_word(image, address + slot * WORD).is_some_and(|target| image.is_code(target))
    });

    valid_layout && methods_are_code
}

fn tile_id_fn(image: &MainImage, tile_builder: usize) -> Option<usize> {
    let id_fn = decode_at(image, tile_builder, ID_CALL_DECODE)
        .iter()
        .find_map(direct_call_target)?;
    let body = decode_at(image, id_fn, ID_FN_DECODE);

    let returns_without_calls = body.iter().any(|i| i.mnemonic() == Mnemonic::Ret)
        && body
            .iter()
            .take_while(|i| i.mnemonic() != Mnemonic::Ret)
            .all(|i| i.mnemonic() != Mnemonic::Call);

    returns_without_calls.then_some(id_fn)
}

fn interactivity_path_in(
    image: &MainImage,
    before: &[Instruction],
    after: &[Instruction],
) -> Option<DownloadPath> {
    let TileCall {
        at: tile_at,
        state,
        out: out_at,
        mut frame,
    } = tile_call_in(before, after)?;
    let tile = after[tile_at].near_branch64() as usize;

    let interactivity_at = (tile_at..after.len()).find(|&at| {
        let found = at > tile_at
            && slot_call_target(image, &after[at]).is_some()
            && frame.value(Register::RDI) == Value::Stack(out_at);

        frame.step(&after[at]);

        found
    })?;
    let interactivity = slot_call_target(image, &after[interactivity_at])?;

    let copy = after.get(interactivity_at + 1)?;
    let base = copy.op0_register();

    if copy.mnemonic() != Mnemonic::Mov
        || copy.op1_kind() != OpKind::Register
        || copy.op1_register() != Register::RAX
    {
        return None;
    }

    let (grow_at, handlers) = (interactivity_at + 2..after.len())
        .take_while(|&at| full_register(after[at].op0_register()) != base)
        .find_map(|at| Some((at, inline_push(image, after, at)?)))?;

    if handlers.base != base || handlers.stride != HANDLER_BYTES {
        return None;
    }

    let into_any = decode_following(image, after[grow_at].next_ip() as usize, EXIT_DECODE)
        .iter()
        .find_map(|instruction| slot_call_target(image, instruction))?;

    Some(DownloadPath::Interactivity {
        tile,
        state,
        interactivity,
        handlers,
        into_any,
    })
}

fn handler_path_in(
    image: &MainImage,
    before: &[Instruction],
    after: &[Instruction],
) -> Option<DownloadPath> {
    let HandlerTileCall {
        at: tile_at,
        state,
        kind,
        vtable,
    } = handler_tile_call_in(before, after)?;

    if !looks_like_click_vtable(image, vtable) {
        return None;
    }

    let tile = after[tile_at].near_branch64() as usize;
    let into_any = decode_following(image, after[tile_at].next_ip() as usize, EXIT_DECODE)
        .iter()
        .find_map(|instruction| slot_call_target(image, instruction))?;

    Some(DownloadPath::Handler {
        tile,
        state,
        kind,
        id_of: tile_id_fn(image, tile),
        into_any,
    })
}

pub fn download_path_in(image: &MainImage, site: usize) -> Option<DownloadPath> {
    let before = decode_up_to(image, site, DOWNLOAD_REACH)?;
    let after = decode_at(image, site, DOWNLOAD_DECODE);

    interactivity_path_in(image, &before, &after)
        .or_else(|| handler_path_in(image, &before, &after))
}

fn download_path(image: &MainImage) -> Option<DownloadPath> {
    let mut paths: Vec<DownloadPath> = image
        .lea_references(&image.find_data(DOWNLOAD_KEY))
        .into_iter()
        .filter_map(|site| download_path_in(image, site))
        .collect();

    paths.dedup();

    match paths[..] {
        [path] => Some(path),
        _ => None,
    }
}

pub fn resolve(image: &MainImage) -> Option<RailButton> {
    let rail_item = rail_item(image).part("rail item")?;
    let items = items_in(&decode_at(image, rail_item, ITEMS_DECODE)).part("items")?;
    let icon = icon_names(image)
        .and_then(|names| icon_index(names, ICON))
        .part("icon")?;

    Some(RailButton {
        rail_item,
        items,
        path: download_path(image).part("Download Apps tile")?,
        icon,
        focus: rail_focus::resolve(image).part("tile focus"),
    })
}

fn is_home(button: &RailButton, model: *const u8, index: usize) -> bool {
    if model.is_null() {
        return false;
    }

    unsafe {
        let len = model.add(button.items.len).cast::<usize>().read_unaligned();
        let items = model
            .add(button.items.ptr)
            .cast::<*const u8>()
            .read_unaligned();

        index < len
            && !items.is_null()
            && items.add(index * button.items.stride).cast::<u32>().read() == HOME_KIND
    }
}

fn send_read_all() {
    fire(
        "marking everything read",
        Request::Act {
            plugin: read_all::ID.to_owned(),
            action: read_all::READ_ALL.to_owned(),
        },
        |_| (),
    );
}

extern "C-unwind" fn clicked(
    _data: *const usize,
    _event: *const c_void,
    _window: *mut c_void,
    _app: *mut c_void,
) {
    let _ = catch_unwind(send_read_all);
}

fn handler() -> *const usize {
    *HANDLER.get_or_init(|| leaked_handler(0_usize) as *mut Shared<usize> as usize) as *const usize
}

fn state_value(word: StateWord, model: *mut u8, window: *mut c_void, model_slot: &usize) -> usize {
    match word {
        StateWord::Unselected => &NOT_SELECTED as *const u8 as usize,
        StateWord::Window => window as usize,
        StateWord::ModelField(offset) => model as usize + offset,
        StateWord::ModelSlot => model_slot as *const usize as usize,
        StateWord::Model => model as usize,
    }
}

fn ensure_tile_focus(button: &RailButton, model: *mut u8, cx: *mut c_void, id: &'static str) {
    if let Some(focus) = &button.focus
        && !cx.is_null()
    {
        let app = unsafe { cx.cast::<*mut c_void>().read() };

        rail_focus::ensure(focus, model, app, id);
    }
}

fn read_all_tile(
    button: &RailButton,
    model: *mut u8,
    window: *mut c_void,
    cx: *mut c_void,
    out: *mut u8,
) {
    let Some(kit) = settings_view::kit() else {
        return;
    };

    let model_slot = model as usize;
    let mut tile = Scratch::new();

    match button.path {
        DownloadPath::Interactivity {
            tile: tile_fn,
            state,
            interactivity: interactivity_fn,
            handlers,
            into_any,
        } => {
            let mut label = [0_usize; LABEL_WORDS];

            function::<Translate>(kit.translate)(
                label.as_mut_ptr().cast(),
                LABEL_KEY.as_ptr(),
                LABEL_KEY.len(),
                message_hash(LABEL_KEY),
                &static_default(LABEL_TEXT),
            );
            label[3] = BUTTON_ID.as_ptr() as usize;
            label[4] = BUTTON_ID.len();
            label[5] = BUTTON_ID.as_ptr() as usize;
            label[6] = BUTTON_ID.len();
            label[7] = usize::from(button.icon);
            label[8] = cx as usize;

            let state = state.map(|word| state_value(word, model, window, &model_slot));

            ensure_tile_focus(button, model, cx, BUTTON_ID);

            function::<TileFn>(tile_fn)(
                tile.at(),
                state.as_ptr(),
                BUTTON_ID.as_ptr(),
                BUTTON_ID.len(),
                BUTTON_ID.as_ptr(),
                BUTTON_ID.len(),
                usize::from(button.icon),
                label.as_ptr(),
                cx,
            );

            let interactivity = function::<InteractivityFn>(interactivity_fn)(tile.at());

            let element = [
                handler() as usize,
                &CLICK_VTABLE as *const ClickVtable as usize,
            ];

            unsafe {
                push_inline(
                    &handlers,
                    interactivity.add(handlers.vec),
                    element.as_ptr().cast(),
                );
            }

            function::<Restyle>(into_any)(out, tile.at());
        }

        DownloadPath::Handler {
            tile: tile_fn,
            state,
            kind,
            id_of,
            into_any,
        } => {
            let mut label = [0_usize; HANDLER_LABEL_WORDS];

            function::<Translate>(kit.translate)(
                label.as_mut_ptr().cast(),
                LABEL_KEY.as_ptr(),
                LABEL_KEY.len(),
                message_hash(LABEL_KEY),
                &static_default(LABEL_TEXT),
            );
            label[3] = &ZERO_SIZED_DATA as *const usize as usize;
            label[4] = &ZERO_SIZED_VTABLE as *const ClickVtable as usize;
            label[5] = usize::from(button.icon) | (usize::from(kind) << 16);
            label[6] = cx as usize;

            let state = state.map(|word| state_value(word, model, window, &model_slot));

            if let Some(id_fn) = id_of {
                let parts = function::<TileIdFn>(id_fn)(u32::from(kind));

                if !parts.ptr.is_null() && parts.len <= MAX_TILE_ID_LEN {
                    let bytes: &'static [u8] =
                        unsafe { std::slice::from_raw_parts(parts.ptr, parts.len) };

                    if let Ok(id) = std::str::from_utf8(bytes) {
                        ensure_tile_focus(button, model, cx, id);
                    }
                }
            }

            function::<HandlerTileFn>(tile_fn)(
                tile.at(),
                state.as_ptr(),
                u32::from(kind),
                u32::from(button.icon),
                label.as_ptr(),
                &ZERO_SIZED_DATA,
                &ZERO_SIZED_VTABLE,
                cx,
            );

            function::<Restyle>(into_any)(out, tile.at());
        }
    }
}

fn stack_under_home(
    button: &RailButton,
    out: *mut u8,
    home: *mut u8,
    model: *mut u8,
    window: *mut c_void,
    cx: *mut c_void,
) {
    let Some(kit) = settings_view::kit() else {
        return;
    };
    let Some(flex) = kit.flex else {
        return;
    };
    let picks = kit.picks;

    let mut tile = Scratch::new();
    let mut first = Scratch::new();
    let mut second = Scratch::new();
    let mut row = Scratch::new();

    read_all_tile(button, model, window, cx, tile.at());

    function::<Make>(picks.div)(first.at(), picks.location as *const c_void);
    function::<Restyle>(picks.column[0])(second.at(), first.at());
    function::<Restyle>(flex.gutter)(first.at(), second.at());
    flex.padding
        .write_rems(first.at(), [GAP_UNDER_HOME_REMS, 0.0, 0.0, 0.0]);
    function::<Combine>(picks.child)(second.at(), first.at(), tile.at());
    function::<Restyle>(kit.into_any)(row.at(), second.at());

    function::<Make>(picks.div)(first.at(), picks.location as *const c_void);
    function::<Restyle>(picks.column[0])(second.at(), first.at());
    function::<Restyle>(picks.column[1])(first.at(), second.at());
    function::<Combine>(picks.child)(second.at(), first.at(), home);
    function::<Combine>(picks.child)(first.at(), second.at(), row.at());
    function::<Restyle>(kit.into_any)(out, first.at());
}

fn wanted(button: &RailButton, model: *const u8, index: usize) -> bool {
    let ready = settings_view::kit().is_some_and(|kit| kit.flex.is_some());

    ready
        && is_home(button, model, index)
        && catch_unwind(|| plugin_switches::is_on(read_all::ID)).unwrap_or(false)
}

#[allow(clippy::too_many_arguments)]
extern "C-unwind" fn rail_item_detour(
    out: *mut u8,
    model: *mut u8,
    index: usize,
    fourth: usize,
    fifth: usize,
    sixth: usize,
    window: *mut c_void,
    cx: *mut c_void,
) -> *mut u8 {
    let original = RAIL_ITEM_ORIGINAL.get();

    remember_main_window(window);

    let Some(button) = BUTTON.get().filter(|button| wanted(button, model, index)) else {
        return original(out, model, index, fourth, fifth, sixth, window, cx);
    };

    let mut home = Scratch::new();

    original(home.at(), model, index, fourth, fifth, sixth, window, cx);

    let stacked = catch_unwind(AssertUnwindSafe(|| {
        stack_under_home(button, out, home.at(), model, window, cx)
    }));

    if stacked.is_err() {
        unsafe { out.copy_from_nonoverlapping(home.at(), ELEMENT_BYTES) };
    }

    out
}

pub struct ReadAllButton;

impl Hook for ReadAllButton {
    fn id(&self) -> &'static str {
        "read-all-button"
    }

    fn summary(&self) -> &'static str {
        "puts a Read All button under Home in the server list (Read All)"
    }

    fn requires(&self) -> &'static [Need] {
        &[Need::Kit(KitId::View)]
    }

    fn locate(&self, image: &MainImage, kits: &Kits, found: &mut Found) -> Located {
        let view = kits.view.filter(|view| view.flex.is_some());

        match resolve(image).filter(|_| view.is_some()) {
            Some(button) => {
                let rail_item = button.rail_item;

                found.keep(button);

                Located::At(rail_item)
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
        let Some(&button) = found.get::<RailButton>() else {
            return Err(HookError::Unresolved { ip: target as u64 });
        };

        let _ = BUTTON.set(button);

        let installed = unsafe {
            InlineHook::install_with(target, rail_item_detour as *const u8, |trampoline| {
                RAIL_ITEM_ORIGINAL.set(trampoline as usize);
            })
        }?;

        plugin_switches::refresh_in_background();

        Ok(installed)
    }
}

#[cfg(test)]
mod tests {
    use super::{super::asm::decode, *};

    const RAIL_ITEM_START: [u8; 89] = [
        0x55, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x53, 0x48, 0x81, 0xec, 0xf8, 0x0f,
        0x00, 0x00, 0x48, 0x89, 0xbc, 0x24, 0xe8, 0x01, 0x00, 0x00, 0x48, 0x89, 0x94, 0x24, 0x50,
        0x04, 0x00, 0x00, 0x4c, 0x89, 0x8c, 0x24, 0x98, 0x00, 0x00, 0x00, 0x48, 0x3b, 0x96, 0x60,
        0x03, 0x00, 0x00, 0x0f, 0x83, 0x92, 0x00, 0x00, 0x00, 0x89, 0xcd, 0x49, 0x89, 0xd7, 0x49,
        0x89, 0xf6, 0x48, 0x8b, 0x86, 0x58, 0x03, 0x00, 0x00, 0x48, 0x89, 0xd1, 0x48, 0xc1, 0xe1,
        0x04, 0x44, 0x8b, 0x2c, 0x08, 0x41, 0x83, 0xfd, 0xff, 0x74, 0x72, 0x45, 0x89, 0xc4,
    ];
    const DOWNLOAD_START: usize = 0xc51f292;
    const DOWNLOAD_SITE: usize = 0xc51f33e;
    const DOWNLOAD_TO_TILE: [u8; 296] = [
        0x55, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x53, 0x48, 0x81, 0xec, 0x68, 0x04,
        0x00, 0x00, 0x4d, 0x89, 0xcf, 0x49, 0x89, 0xd4, 0x49, 0x89, 0xf6, 0x48, 0x89, 0x7c, 0x24,
        0x10, 0x8a, 0x86, 0x28, 0x07, 0x00, 0x00, 0x0a, 0x86, 0x2a, 0x07, 0x00, 0x00, 0x0f, 0xb6,
        0x96, 0x29, 0x07, 0x00, 0x00, 0xa8, 0x01, 0xb8, 0x01, 0x00, 0x00, 0x00, 0x0f, 0x44, 0xc2,
        0x48, 0x8d, 0x54, 0x24, 0x0f, 0x88, 0x02, 0x40, 0x8a, 0xae, 0x32, 0x07, 0x00, 0x00, 0x48,
        0x8d, 0x44, 0x24, 0x38, 0x48, 0x89, 0x30, 0x48, 0x8d, 0x9e, 0xd0, 0x04, 0x00, 0x00, 0x48,
        0x89, 0x54, 0x24, 0x40, 0x4c, 0x89, 0x44, 0x24, 0x48, 0x48, 0x89, 0x5c, 0x24, 0x50, 0x48,
        0x89, 0x44, 0x24, 0x58, 0x8b, 0x01, 0x83, 0xf8, 0x0c, 0x0f, 0x84, 0x7c, 0x01, 0x00, 0x00,
        0x83, 0xf8, 0x0e, 0x0f, 0x85, 0x58, 0x02, 0x00, 0x00, 0x48, 0x8d, 0x05, 0xd6, 0x68, 0x41,
        0xf5, 0x4c, 0x8d, 0x84, 0x24, 0x40, 0x02, 0x00, 0x00, 0x49, 0x89, 0x00, 0xbb, 0x0d, 0x00,
        0x00, 0x00, 0x49, 0x89, 0x58, 0x08, 0x49, 0xc7, 0x40, 0x10, 0x01, 0x00, 0x00, 0x00, 0x49,
        0xc7, 0x40, 0x18, 0x00, 0x00, 0x00, 0x00, 0x48, 0x8d, 0x35, 0xb8, 0x68, 0x41, 0xf5, 0x4c,
        0x8d, 0xa4, 0x24, 0x50, 0x01, 0x00, 0x00, 0x48, 0xb9, 0x67, 0xb8, 0xf0, 0xac, 0x95, 0x3a,
        0x0a, 0x70, 0xba, 0x0d, 0x00, 0x00, 0x00, 0x4c, 0x89, 0xe7, 0xff, 0x15, 0x4b, 0xd3, 0x87,
        0x0d, 0x48, 0x8d, 0x15, 0x46, 0x68, 0x41, 0xf5, 0x49, 0x89, 0x54, 0x24, 0x18, 0x49, 0x89,
        0x5c, 0x24, 0x20, 0x49, 0x89, 0x54, 0x24, 0x28, 0x49, 0x89, 0x5c, 0x24, 0x30, 0x66, 0x41,
        0xc7, 0x44, 0x24, 0x38, 0xa6, 0x00, 0x4d, 0x89, 0x7c, 0x24, 0x40, 0x48, 0x83, 0xec, 0x08,
        0x48, 0x8d, 0xbc, 0x24, 0x48, 0x02, 0x00, 0x00, 0x48, 0x8d, 0x74, 0x24, 0x48, 0xb9, 0x0d,
        0x00, 0x00, 0x00, 0x41, 0xb9, 0x0d, 0x00, 0x00, 0x00, 0x49, 0x89, 0xd0, 0x41, 0x57, 0x41,
        0x54, 0x68, 0xa6, 0x00, 0x00, 0x00, 0xe8, 0x73, 0x38, 0xfd, 0xff,
    ];

    #[test]
    fn reads_the_rail_items_from_the_bounds_check() {
        assert_eq!(
            items_in(&decode(&RAIL_ITEM_START, 0xc5065d6)),
            Some(RailItems {
                len: 0x360,
                ptr: 0x358,
                stride: 16,
            })
        );
    }

    #[test]
    fn reads_the_tile_state_from_the_download_tile() {
        let split = DOWNLOAD_SITE - DOWNLOAD_START;
        let before = decode(&DOWNLOAD_TO_TILE[..split], DOWNLOAD_START);
        let after = decode(&DOWNLOAD_TO_TILE[split..], DOWNLOAD_SITE);

        let tile = tile_call_in(&before, &after).expect("the tile call");

        assert_eq!(after[tile.at].near_branch64(), 0xc4f2c2d);
        assert_eq!(
            tile.state,
            [
                StateWord::Unselected,
                StateWord::Window,
                StateWord::ModelField(0x4d0),
                StateWord::ModelSlot,
            ]
        );
        assert_eq!(tile.out, 0x240);
    }

    #[test]
    fn reads_a_handler_taking_tile_call_and_rejects_near_misses() {
        let before = decode(
            &[
                0x53, 0x48, 0x81, 0xec, 0xa8, 0x06, 0x00, 0x00, 0x4d, 0x89, 0xcc, 0x49, 0x89, 0xf7,
                0x48, 0x8d, 0x74, 0x24, 0x0f, 0x88, 0x06, 0x48, 0x89, 0x74, 0x24, 0x38, 0x4c, 0x89,
                0x44, 0x24, 0x40, 0x4c, 0x89, 0x7c, 0x24, 0x48,
            ],
            0x1000,
        );
        let after_bytes: [u8; 45] = [
            0x4c, 0x8d, 0x84, 0x24, 0xf0, 0x01, 0x00, 0x00, 0x4c, 0x8d, 0x15, 0x00, 0x10, 0x00,
            0x00, 0x4c, 0x8d, 0xbc, 0x24, 0xf0, 0x02, 0x00, 0x00, 0x48, 0x8d, 0x74, 0x24, 0x38,
            0x4c, 0x89, 0xff, 0xba, 0x0b, 0x00, 0x00, 0x00, 0x41, 0x54, 0x41, 0x52, 0xe8, 0x00,
            0x01, 0x00, 0x00,
        ];
        let after = decode(&after_bytes, 0x1100);

        let found = handler_tile_call_in(&before, &after).expect("handler tile call");

        assert_eq!(
            found.state,
            [StateWord::Unselected, StateWord::Window, StateWord::Model]
        );
        assert_eq!(found.kind, 0x0b);
        assert_eq!(found.vtable, 0x210f);

        let mut wrong_push = after_bytes;

        wrong_push[37] = 0x57;

        assert!(handler_tile_call_in(&before, &decode(&wrong_push, 0x1100)).is_none());
    }
}
