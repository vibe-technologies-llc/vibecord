use std::{
    collections::BTreeMap,
    ffi::c_void,
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{
        OnceLock,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
    time::Duration,
};

use iced_x86::{Instruction, Mnemonic, OpKind, Register};
use tracing::warn;
use vibecord_control::Client;

use super::{
    asm::{
        InlinePush, WORD, decode_at, decode_up_to, general_register, inline_push, last_before,
        offset_from, push_inline, slot_call_target,
    },
    frames::remember_main_window,
    plugin_switches,
    rail_focus::{self, RailFocus},
    settings_icon::{icon_index, icon_names},
    settings_page::settings_pages,
    settings_view::{self, MessageDefault, message_hash, static_default},
};
use crate::{
    hook::{HookError, InlineHook},
    image::{Located, MainImage},
    registry::Hook,
    scan::Pattern,
};

const HOME_FACE: &[u8] = b"home-face";
const RAIL_ITEM_PROLOGUE: &str = "55 41 57 41 56 41 55 41 54 53 48 81 ec";
const RAIL_ITEM_REACH: usize = 0x2000;
const ITEMS_DECODE: usize = 0x100;
const HOME_KIND: u32 = 0;
const DOWNLOAD_KEY: &[u8] = b"DOWNLOAD_APPS";
const DOWNLOAD_REACH: usize = 0x200;
const DOWNLOAD_DECODE: usize = 0x200;
const TILE_STACK_ARGUMENTS: usize = 3;
const STATE_WORDS: usize = 4;
const HANDLER_BYTES: usize = 2 * WORD;
const EXIT_DECODE: usize = 0x60;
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
const READ_ALL: &str = "read-all";
const READ_ALL_ACTION: &str = "read_all";
const BUTTON_ID: &str = "rail-vibecord-read-all";
const LABEL_KEY: &str = "VIBECORD_RAIL_READ_ALL";
const LABEL_TEXT: &str = "Read All";
const ICON: &str = "DoubleCheckmark";
const CONTROL_TIMEOUT: Duration = Duration::from_millis(500);
const ACTION_THREAD: &str = "vibecord-read-all";
const SHARED_FOREVER: usize = 1 << 40;
const SCRATCH_BYTES: usize = 0x1000;
const ELEMENT_BYTES: usize = 32;
const LABEL_WORDS: usize = 9;
const GAP_UNDER_HOME_REMS: f32 = 0.5;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StateWord {
    Unselected,
    Window,
    ModelField(usize),
    ModelSlot,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DownloadPath {
    pub tile: usize,
    pub state: [StateWord; STATE_WORDS],
    pub interactivity: usize,
    pub handlers: InlinePush,
    pub into_any: usize,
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
    Byte,
    Unknown,
}

struct Frame {
    registers: BTreeMap<Register, Value>,
    stack: BTreeMap<i64, Value>,
    depth: i64,
    lost: bool,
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

#[repr(C)]
struct ClickVtable {
    drop: extern "C" fn(*mut usize),
    size: usize,
    align: usize,
    call_once: Click,
    call_mut: Click,
    call: Click,
}

type Click = extern "C-unwind" fn(*const usize, *const c_void, *mut c_void, *mut c_void);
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
type InteractivityFn = extern "C-unwind" fn(*mut u8) -> *mut u8;
type Restyle = extern "C-unwind" fn(*mut u8, *mut u8) -> *mut u8;
type Make = extern "C-unwind" fn(*mut u8, *const c_void) -> *mut u8;
type Combine = extern "C-unwind" fn(*mut u8, *mut u8, *mut u8) -> *mut u8;
type Translate =
    extern "C-unwind" fn(*mut u8, *const u8, usize, u64, *const MessageDefault) -> *mut u8;

extern "C" fn keep(_: *mut usize) {}

static CLICK_VTABLE: ClickVtable = ClickVtable {
    drop: keep,
    size: size_of::<usize>(),
    align: align_of::<usize>(),
    call_once: clicked,
    call_mut: clicked,
    call: clicked,
};
static NOT_SELECTED: u8 = 0;
static BUTTON: OnceLock<RailButton> = OnceLock::new();
static RAIL_ITEM_ORIGINAL: AtomicUsize = AtomicUsize::new(0);
static HANDLER: OnceLock<usize> = OnceLock::new();

fn function<T: Copy>(address: usize) -> T {
    unsafe { std::mem::transmute_copy::<usize, T>(&address) }
}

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
                let value = match (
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

            _ if instruction.op0_kind() == OpKind::Register => self.set(target, Value::Unknown),
            _ => {}
        }
    }

    fn state_word(&self, at: i64) -> Option<StateWord> {
        match self.stack.get(&at)? {
            Value::Argument(WINDOW) => Some(StateWord::Window),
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

fn decodes_to(image: &MainImage, start: usize, site: usize) -> bool {
    site.checked_sub(start).is_some_and(|reach| {
        decode_at(image, start, reach)
            .last()
            .is_some_and(|instruction| instruction.next_ip() as usize == site)
    })
}

fn rail_item(image: &MainImage) -> Option<usize> {
    let prologue = RAIL_ITEM_PROLOGUE.parse::<Pattern>().ok()?;

    let mut starts: Vec<usize> = image
        .lea_references(&image.find_data(HOME_FACE))
        .into_iter()
        .filter_map(|site| {
            last_before(image, site, RAIL_ITEM_REACH, &prologue)
                .filter(|&start| decodes_to(image, start, site))
        })
        .collect();

    starts.sort_unstable();
    starts.dedup();

    match starts[..] {
        [start] => Some(start),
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

fn tile_call(after: &[Instruction]) -> Option<usize> {
    let at = after.iter().position(is_direct_call)?;
    let pushes = after.get(at.checked_sub(TILE_STACK_ARGUMENTS)?..at)?;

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
    let at = tile_call(after)?;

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
        *word = frame.state_word(state_at + (index * WORD) as i64)?;
    }

    Some(TileCall {
        at,
        state,
        out,
        frame,
    })
}

pub fn download_path_in(image: &MainImage, site: usize) -> Option<DownloadPath> {
    let before = decode_up_to(image, site, DOWNLOAD_REACH)?;
    let after = decode_at(image, site, DOWNLOAD_DECODE);

    let TileCall {
        at: tile_at,
        state,
        out: out_at,
        mut frame,
    } = tile_call_in(&before, &after)?;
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
        .find_map(|at| Some((at, inline_push(image, &after, at)?)))?;

    if handlers.base != base || handlers.stride != HANDLER_BYTES {
        return None;
    }

    let exit = after[grow_at..]
        .iter()
        .find(|instruction| {
            instruction.mnemonic() == Mnemonic::Jmp
                && instruction.op0_kind() == OpKind::NearBranch64
        })?
        .near_branch64() as usize;
    let into_any = decode_at(image, exit, EXIT_DECODE)
        .iter()
        .find_map(|instruction| slot_call_target(image, instruction))?;

    Some(DownloadPath {
        tile,
        state,
        interactivity,
        handlers,
        into_any,
    })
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
    let rail_item = rail_item(image)?;
    let items = items_in(&decode_at(image, rail_item, ITEMS_DECODE))?;
    let icon = icon_names(image).and_then(|names| icon_index(names, ICON))?;

    Some(RailButton {
        rail_item,
        items,
        path: download_path(image)?,
        icon,
        focus: rail_focus::resolve(image),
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
    let spawned = thread::Builder::new().name(ACTION_THREAD.into()).spawn(|| {
        if let Err(error) = Client::from_env(CONTROL_TIMEOUT)
            .and_then(|mut client| client.act(READ_ALL, READ_ALL_ACTION))
        {
            warn!(%error, "asking Read All to mark everything read failed");
        }
    });

    if let Err(error) = spawned {
        warn!(%error, "starting the Read All request failed");
    }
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
    *HANDLER.get_or_init(|| {
        let shared: &'static mut [usize; 3] =
            Box::leak(Box::new([SHARED_FOREVER, SHARED_FOREVER, 0]));

        shared.as_ptr() as usize
    }) as *const usize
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
    let path = button.path;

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

    let model_slot = model as usize;
    let state = path.state.map(|word| match word {
        StateWord::Unselected => &NOT_SELECTED as *const u8 as usize,
        StateWord::Window => window as usize,
        StateWord::ModelField(offset) => model as usize + offset,
        StateWord::ModelSlot => &model_slot as *const usize as usize,
    });
    let mut tile = Scratch::new();

    if let Some(focus) = &button.focus
        && !cx.is_null()
    {
        let app = unsafe { cx.cast::<*mut c_void>().read() };

        rail_focus::ensure(focus, model, app, BUTTON_ID);
    }

    function::<TileFn>(path.tile)(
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

    let interactivity = function::<InteractivityFn>(path.interactivity)(tile.at());

    let element = [
        handler() as usize,
        &CLICK_VTABLE as *const ClickVtable as usize,
    ];

    unsafe {
        push_inline(
            &path.handlers,
            interactivity.add(path.handlers.vec),
            element.as_ptr().cast(),
        );
    }

    function::<Restyle>(path.into_any)(out, tile.at());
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
        && catch_unwind(|| plugin_switches::is_on(READ_ALL)).unwrap_or(false)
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
    let original = function::<RailItemFn>(RAIL_ITEM_ORIGINAL.load(Ordering::Acquire));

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

    fn locate(&self, image: &MainImage) -> Located {
        let view = settings_pages(image)
            .and_then(|pages| pages.view)
            .filter(|view| view.flex.is_some());

        if let Some(view) = view {
            settings_view::install_kit(view);
        }

        match resolve(image).filter(|_| view.is_some()) {
            Some(button) => {
                let _ = BUTTON.set(button);

                Located::At(button.rail_item)
            }

            None => Located::NotFound,
        }
    }

    unsafe fn install(&self, target: *mut u8) -> Result<InlineHook, HookError> {
        let installed = unsafe {
            InlineHook::install_with(target, rail_item_detour as *const u8, |trampoline| {
                RAIL_ITEM_ORIGINAL.store(trampoline as usize, Ordering::Release);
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
}
