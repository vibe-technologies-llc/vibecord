use std::{
    cell::Cell,
    collections::HashMap,
    ffi::c_void,
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{
        OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use iced_x86::{Instruction, Mnemonic, OpKind, Register};
use parking_lot::Mutex;
use serde_json::Value;
use vibecord_control::{Request, Response, known::who_reacted};

use super::{
    asm::{
        KEPT_REGISTERS, WORD, behind_thunk, call_target, decode, decode_at, decode_up_to,
        general_register, last_before, only, read_word, register_copy, saved_registers_start,
        slot_call, until_return, writes_its_first_operand,
    },
    control_feed::{Answer, Due, Pace, Schedule, Source, nudge, settle_owed_redraw},
    ffi::{ClickVtable, Interner, Original, ScopedCell, Scratch, Shared, function, leaked_handler},
    kits::{KitId, Kits},
    main_thread,
    platform_badges::{Places, avatar_builder},
    profile_popout::{self, Place, Popout},
    settings_view::ViewKit,
    widgets::{ElementButton, element_button},
};
use crate::{
    hook::{HookError, InlineHook},
    image::{Located, MainImage},
    parts::Part,
    registry::{Found, Hook, HookName, Need},
    scan::Pattern,
};

const ID_FORMAT: &[u8] = b"reaction-{}-{}reaction-skin-";
const COUNT_SLOT_NAME: &[u8] = b"count";
const AVATAR_TYPE: &[u8] = b"mana_gpui::components::avatar::Avatar";
const AVATAR_ANY_PROLOGUE: &str = "53 48 81 ec ? ? ? ? 48 89 fb";
const HASH_BEFORE: usize = 0x200;
const COUNT_SCAN_BYTES: usize = 0x1400;
const COUNT_SETUP_WINDOW: usize = 16;
const FACTORY_SCAN_BYTES: usize = 0x200;
const COUNT_CLOSURE_BYTES: usize = 0x200;
const STR_TERMINATOR: u64 = 0xFF;
const AVATAR_PROVIDER_CALL: &str = "ff 90 ? ? ? ? 48 83 c4 30 ba";
const SUB_RSP_IMM32: &str = "48 81 ec";
const AVATAR_ENTRY_REACH: usize = 0x100;
const SAVED_REGISTER_BYTES: usize = 12;
const PROVIDER_CALL_BYTES: usize = 6;
const AVATAR_STACK_ARGUMENTS: usize = 6;
const AVATAR_APP_ARGUMENT: usize = 5;
const AVATAR_ANY_SETUP: usize = 0x40;
const ARGUMENT_REGISTERS: [Register; 6] = [
    Register::RDI,
    Register::RSI,
    Register::RDX,
    Register::RCX,
    Register::R8,
    Register::R9,
];
const RENDER_AFTER: usize = 0x3000;
const VTABLE_REACH: u64 = 0x80;
const AVATAR_ANY_BEFORE: usize = 0x80;
const VTABLE_SIZE_LIMIT: usize = 0x10000;
const RC_COUNTS: usize = 2 * size_of::<usize>();
const NORMAL_SUFFIX: &str = "-n";
const KEY_LEN_LIMIT: usize = 256;
const PILLS_KEPT: usize = 16_384;
const SMALLEST_AVATAR: usize = 0;
const AVATAR_GAP_REMS: f32 = 0.25;
const RETRY_AFTER: Duration = Duration::from_secs(1);
const DRAWN_PACE: Pace = Pace {
    fresh_for: Duration::from_millis(100),
    retry_after: RETRY_AFTER,
};
const WATCH_PACE: Pace = Pace {
    fresh_for: Duration::from_millis(500),
    retry_after: RETRY_AFTER,
};
const ASK_AT_MOST: usize = 100;
const NAMES_KEPT: usize = 10_000;
const WAIT_AT_MOST: Duration = Duration::from_secs(10);
const DISCORD_EPOCH_MILLIS: u64 = 1_420_070_400_000;
const TIMESTAMP_SHIFT: u32 = 22;
const DAY_MILLIS: u64 = 86_400_000;
const NO_GUILD: usize = 0;
const NO_FLAG: usize = 0;
const SET_FLAG: usize = 1;
const BUTTON_LABEL_KEY: &str = "VIBECORD_REACTOR_OPEN_PROFILE";
const BUTTON_LABEL_TEXT: &str = "Open profile";
const AVATAR_PIXELS: f32 = 16.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IdHash {
    pub site: usize,
    pub slot: usize,
    pub hasher: u64,
    pub message: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DynFnVtable {
    pub size: usize,
    pub align: usize,
    pub call: usize,
}

impl DynFnVtable {
    pub fn from_words(words: [usize; 6], is_code: impl Fn(usize) -> bool) -> Option<Self> {
        let [drop, size, align, call_once, call_mut, call] = words;

        let shaped = size > 0
            && size <= VTABLE_SIZE_LIMIT
            && size.is_multiple_of(size_of::<usize>())
            && align.is_power_of_two()
            && align <= RC_COUNTS
            && call_mut == call
            && [drop, call_once, call].into_iter().all(is_code);

        shaped.then_some(Self { size, align, call })
    }

    pub fn value_offset(&self) -> usize {
        RC_COUNTS.next_multiple_of(self.align)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PillBuilder {
    pub site: usize,
    pub slot: usize,
    pub vtable: usize,
    pub closure: DynFnVtable,
}

#[derive(Clone, Copy, Debug)]
pub struct Kit {
    ids: IdHash,
    id_original: usize,
    builder: PillBuilder,
    build: usize,
    count: Option<usize>,
    avatar: usize,
    avatar_any: usize,
    view: ViewKit,
    centre: Option<usize>,
    popout: Option<Popout>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Reactor {
    id: u64,
    name: &'static str,
}

type Reactions = Vec<(String, Vec<(u64, String)>)>;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Answered {
    reactions: Reactions,
    channel: Option<u64>,
    guild: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Drawn {
    message: u64,
    key: String,
}

#[derive(Clone, Debug)]
struct Pill {
    drawn: Drawn,
    app: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct PendingPill {
    message: u64,
    app: usize,
    reactors: Vec<Reactor>,
}

#[derive(Default)]
struct Known {
    reactors: HashMap<u64, Vec<(String, Vec<Reactor>)>>,
    places: HashMap<u64, Place>,
    waiting: HashMap<(u64, String), Instant>,
    wanted: Vec<u64>,
    asked: Vec<u64>,
    schedule: Schedule,
}

struct MessageReactors;

impl Known {
    fn is_waiting(&self, now: Instant) -> bool {
        self.waiting
            .values()
            .any(|since| now.duration_since(*since) < WAIT_AT_MOST)
    }

    fn due(&self, can_redraw: bool, now: Instant) -> Option<Due> {
        if self.schedule.is_asking() {
            return None;
        }

        let watched = (can_redraw && self.is_waiting(now))
            .then(|| self.schedule.rests_until(WATCH_PACE).unwrap_or(now));

        self.schedule
            .due_at(DRAWN_PACE, now)
            .into_iter()
            .chain(watched)
            .min()
            .map(Due::calmly)
    }

    fn begin(&mut self, now: Instant) -> bool {
        self.still_waiting(now);
        self.asked = std::mem::take(&mut self.wanted);
        self.schedule.begin(now);

        if self.asked.is_empty() {
            self.schedule.answered(now);
        }

        !self.asked.is_empty()
    }

    fn want(&mut self, message: u64) -> bool {
        if !self.wanted.contains(&message) && self.wanted.len() < ASK_AT_MOST {
            self.wanted.push(message);
        }

        self.schedule.want()
    }

    fn reactors_on(&self, message: u64, key: &str) -> Vec<Reactor> {
        self.reactors
            .get(&message)
            .and_then(|reactions| reactions.iter().find(|(known, _)| known == key))
            .map(|(_, reactors)| reactors.clone())
            .unwrap_or_default()
    }

    fn drew(&mut self, message: u64, key: &str, showed_reactors: bool, now: Instant) {
        let pill = (message, key.to_owned());

        if showed_reactors {
            self.waiting.remove(&pill);
        } else {
            self.waiting.entry(pill).or_insert(now);
        }
    }

    fn still_waiting(&mut self, now: Instant) {
        self.waiting
            .retain(|_, since| now.duration_since(*since) < WAIT_AT_MOST);

        let waiting: Vec<u64> = self.waiting.keys().map(|(message, _)| *message).collect();

        for message in waiting {
            self.want(message);
        }
    }
}

type WriteFn = extern "C-unwind" fn(*mut u8, *const u8, usize) -> usize;
type BuildFn =
    extern "C-unwind" fn(usize, usize, usize, usize, usize, *const usize, usize) -> usize;
type RenderFn = extern "C-unwind" fn(*mut u8, *const u8, *mut c_void, *mut c_void) -> *mut u8;
type AvatarFn = extern "C-unwind" fn(
    *mut u8,
    u64,
    usize,
    u64,
    *const u8,
    usize,
    usize,
    usize,
    usize,
    usize,
    usize,
    *mut c_void,
) -> *mut u8;
type MakeFn = extern "C-unwind" fn(*mut u8, *const c_void) -> *mut u8;
type RestyleFn = extern "C-unwind" fn(*mut u8, *mut u8) -> *mut u8;
type ChildFn = extern "C-unwind" fn(*mut u8, *mut u8, *mut u8) -> *mut u8;

static KIT: OnceLock<Kit> = OnceLock::new();
static ID_ORIGINAL: Original<WriteFn> = Original::new();
static BUILD_ORIGINAL: Original<BuildFn> = Original::new();
static RENDER_ORIGINAL: Original<RenderFn> = Original::new();
static COUNT_ORIGINAL: Original<RenderFn> = Original::new();
static IDS_SEEN: AtomicBool = AtomicBool::new(false);
static PILLS_SEEN: AtomicBool = AtomicBool::new(false);
static PENDING: Mutex<Option<Drawn>> = Mutex::new(None);
static PILLS: Mutex<Option<HashMap<usize, Pill>>> = Mutex::new(None);
static KNOWN: Mutex<Option<Known>> = Mutex::new(None);
static MESSAGE_REACTORS: MessageReactors = MessageReactors;
static NAMES: Interner = Interner::new(NAMES_KEPT);
static REACTOR_IDS: Mutex<Option<HashMap<u64, &'static str>>> = Mutex::new(None);
static REACTOR_DATA: Mutex<Option<HashMap<(u64, u64), &'static ClickData>>> = Mutex::new(None);
static REACTOR_CLICK: ClickVtable = ClickVtable::new(reactor_clicked);

thread_local! {
    static DRAWING_PILL: Cell<*mut Option<PendingPill>> = const { Cell::new(std::ptr::null_mut()) };
}

fn with_pending<R>(pending: Option<PendingPill>, run: impl FnOnce() -> R) -> R {
    let mut slot = pending;

    let _scope = ScopedCell::enter(&DRAWING_PILL, std::ptr::from_mut(&mut slot));

    run()
}

fn take_pending() -> Option<PendingPill> {
    let slot = DRAWING_PILL.get();

    if slot.is_null() {
        return None;
    }

    unsafe { (*slot).take() }
}

fn reactor_id(user: u64) -> &'static str {
    REACTOR_IDS
        .lock()
        .get_or_insert_with(HashMap::new)
        .entry(user)
        .or_insert_with(|| Box::leak(format!("vibecord-reactor-{user}").into_boxed_str()))
}

type ClickData = Shared<[usize; 2]>;

fn reactor_data(user: u64, message: u64) -> &'static ClickData {
    REACTOR_DATA
        .lock()
        .get_or_insert_with(HashMap::new)
        .entry((user, message))
        .or_insert_with(|| leaked_handler([user as usize, message as usize]))
}

fn place_of(message: u64) -> Place {
    KNOWN
        .lock()
        .as_ref()
        .and_then(|known| known.places.get(&message).copied())
        .unwrap_or(Place {
            message: Some(message),
            ..Place::default()
        })
}

extern "C-unwind" fn reactor_clicked(
    data: *const usize,
    _event: *const c_void,
    window: *mut c_void,
    app: *mut c_void,
) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        let (user, message) = unsafe { (data.read() as u64, data.add(1).read() as u64) };

        profile_popout::open(window, app, user, place_of(message));
    }));
}

fn clickable(avatar: *mut u8, user: u64, message: u64, out: *mut u8) -> bool {
    if !profile_popout::available() {
        return false;
    }

    element_button(
        out,
        avatar,
        &ElementButton {
            id: reactor_id(user),
            label_key: BUTTON_LABEL_KEY,
            label_text: BUTTON_LABEL_TEXT,
            size: AVATAR_PIXELS,
            data: std::ptr::from_ref(reactor_data(user, message)).cast(),
            vtable: &REACTOR_CLICK,
        },
    )
}

fn stack_address(instruction: &Instruction, register: Register) -> Option<u64> {
    let loads = instruction.mnemonic() == Mnemonic::Lea
        && instruction.op0_register() == register
        && instruction.memory_base() == Register::RSP
        && instruction.memory_index() == Register::None;

    loads.then(|| instruction.memory_displacement64())
}

fn stack_read(instruction: &Instruction, register: Register) -> Option<u64> {
    let reads = instruction.mnemonic() == Mnemonic::Mov
        && instruction.op0_kind() == OpKind::Register
        && instruction.op0_register() == register
        && instruction.op1_kind() == OpKind::Memory
        && instruction.memory_base() == Register::RSP
        && instruction.memory_index() == Register::None;

    reads.then(|| instruction.memory_displacement64())
}

fn moves_rsp(instruction: &Instruction) -> bool {
    matches!(instruction.mnemonic(), Mnemonic::Push | Mnemonic::Pop)
        || (instruction.op_count() > 0
            && instruction.op0_kind() == OpKind::Register
            && instruction.op0_register() == Register::RSP)
}

fn sets_immediate(instruction: &Instruction, register: Register, value: u64) -> bool {
    instruction.mnemonic() == Mnemonic::Mov
        && instruction.op0_kind() == OpKind::Register
        && instruction.op0_register() == register
        && matches!(
            instruction.op1_kind(),
            OpKind::Immediate32 | OpKind::Immediate32to64
        )
        && instruction.immediate(1) == value
}

fn setup_start(calls: &[usize], nth: usize) -> usize {
    nth.checked_sub(1).map_or(0, |previous| calls[previous] + 1)
}

fn setup_of<'a>(instructions: &'a [Instruction], calls: &[usize], nth: usize) -> &'a [Instruction] {
    &instructions[setup_start(calls, nth)..calls[nth]]
}

pub fn id_hash(before: &[Instruction]) -> Option<IdHash> {
    let calls: Vec<usize> = before
        .iter()
        .enumerate()
        .filter(|(_, instruction)| instruction.mnemonic() == Mnemonic::Call)
        .map(|(at, _)| at)
        .collect();
    let [.., hash, write, terminator] = calls[..] else {
        return None;
    };
    let nth = calls.len() - 3;

    let slot = slot_call(&before[write])?;

    slot_call(&before[hash])?;
    slot_call(&before[terminator])?;

    let write_setup = setup_of(before, &calls, nth + 1);
    let hasher = write_setup
        .iter()
        .find_map(|instruction| stack_address(instruction, Register::RDI))?;
    let key = write_setup
        .iter()
        .find_map(|instruction| stack_read(instruction, Register::RSI))?;
    let key_len = write_setup
        .iter()
        .find_map(|instruction| stack_read(instruction, Register::RDX))?;

    let message = setup_of(before, &calls, nth)
        .iter()
        .find_map(|instruction| stack_address(instruction, Register::RDI))?;

    let hashes_a_str = setup_of(before, &calls, nth + 2)
        .iter()
        .any(|instruction| sets_immediate(instruction, Register::ESI, STR_TERMINATOR));
    let frame_kept = !before[setup_start(&calls, nth)..write]
        .iter()
        .any(|instruction| instruction.mnemonic() != Mnemonic::Call && moves_rsp(instruction));

    let shaped = key_len == key + WORD as u64 && message != hasher && hashes_a_str && frame_kept;

    shaped.then_some(IdHash {
        site: before[write].ip() as usize,
        slot,
        hasher,
        message,
    })
}

fn pushes_stack_argument(instruction: &Instruction) -> bool {
    instruction.mnemonic() == Mnemonic::Push
        && instruction.op0_kind() == OpKind::Memory
        && instruction.memory_base() == Register::RSP
}

pub fn pill_builder(
    render: &[Instruction],
    vtable_at: impl Fn(usize) -> Option<DynFnVtable>,
) -> Option<PillBuilder> {
    render.windows(2).enumerate().find_map(|(at, pair)| {
        let slot = slot_call(&pair[1]).filter(|_| pushes_stack_argument(&pair[0]))?;
        let reach = pair[1].ip().saturating_sub(VTABLE_REACH);

        render[..at]
            .iter()
            .rev()
            .take_while(|instruction| instruction.ip() >= reach)
            .filter(|instruction| {
                instruction.mnemonic() == Mnemonic::Lea && instruction.is_ip_rel_memory_operand()
            })
            .find_map(|instruction| {
                let vtable = instruction.ip_rel_memory_address() as usize;

                vtable_at(vtable).map(|closure| PillBuilder {
                    site: pair[1].ip() as usize,
                    slot,
                    vtable,
                    closure,
                })
            })
    })
}

fn vtable_at(image: &MainImage, at: usize) -> Option<DynFnVtable> {
    let mut words = [0; 6];

    for (index, word) in words.iter_mut().enumerate() {
        *word = read_word(image, at + index * size_of::<usize>())?;
    }

    DynFnVtable::from_words(words, |address| image.is_code(address))
}

fn avatar_any(image: &MainImage) -> Option<usize> {
    let pattern: Pattern = AVATAR_ANY_PROLOGUE.parse().ok()?;

    let found: Vec<usize> = image
        .lea_references(&image.find_data(AVATAR_TYPE))
        .into_iter()
        .filter_map(|lea| {
            let (from, code) = image.code_before(lea, AVATAR_ANY_BEFORE)?;

            pattern.find_all(code).last().map(|start| from + start)
        })
        .collect();

    only(found)
}

pub fn copied_size(setup: &[Instruction]) -> Option<u32> {
    setup
        .iter()
        .take_while(|instruction| instruction.mnemonic() != Mnemonic::Call)
        .find_map(|instruction| {
            (instruction.mnemonic() == Mnemonic::Mov
                && instruction.op0_kind() == OpKind::Register
                && instruction.op0_register() == Register::EDX
                && instruction.op1_kind() == OpKind::Immediate32)
                .then(|| instruction.immediate32())
        })
}

fn frame_size(instructions: &[Instruction]) -> Option<u64> {
    let pushes = instructions
        .iter()
        .take_while(|instruction| instruction.mnemonic() == Mnemonic::Push)
        .count();
    let reserve = instructions.get(pushes)?;

    let reserves = reserve.mnemonic() == Mnemonic::Sub
        && reserve.op0_kind() == OpKind::Register
        && reserve.op0_register() == Register::RSP
        && matches!(
            reserve.op1_kind(),
            OpKind::Immediate32to64 | OpKind::Immediate8to64
        );

    reserves.then(|| (pushes * WORD) as u64 + reserve.immediate(1))
}

fn copies_register(instruction: &Instruction, register: Register) -> bool {
    instruction.mnemonic() == Mnemonic::Mov
        && instruction.op0_kind() == OpKind::Register
        && instruction.op1_kind() == OpKind::Register
        && instruction.op1_register() == register
}

pub fn provides_avatars(instructions: &[Instruction]) -> bool {
    let Some(frame) = frame_size(instructions) else {
        return false;
    };
    let Some(first_call) = instructions
        .iter()
        .position(|instruction| instruction.mnemonic() == Mnemonic::Call)
    else {
        return false;
    };
    let Some((provider, before_provider)) = instructions.split_last() else {
        return false;
    };

    let setup = &instructions[..first_call];
    let app_argument = frame + WORD as u64 + (AVATAR_APP_ARGUMENT * WORD) as u64;

    let keeps_arguments = ARGUMENT_REGISTERS.iter().all(|register| {
        setup
            .iter()
            .any(|instruction| copies_register(instruction, *register))
    });
    let asks_the_app = slot_call(&instructions[first_call]).is_some()
        && setup
            .iter()
            .any(|instruction| stack_read(instruction, Register::RDI) == Some(app_argument));
    let calls_the_provider = provider.mnemonic() == Mnemonic::Call
        && provider.op0_kind() == OpKind::Memory
        && provider.memory_base() == Register::RAX;
    let passes_the_stack_arguments = before_provider[first_call..]
        .iter()
        .filter(|instruction| instruction.mnemonic() == Mnemonic::Push)
        .count()
        == AVATAR_STACK_ARGUMENTS;

    keeps_arguments && asks_the_app && calls_the_provider && passes_the_stack_arguments
}

fn avatar_entry(image: &MainImage, site: usize) -> Option<usize> {
    let reserve: Pattern = SUB_RSP_IMM32.parse().ok()?;

    let sub = last_before(image, site, AVATAR_ENTRY_REACH, &reserve)?;
    let (from, pushes) = image.code_before(sub, SAVED_REGISTER_BYTES)?;

    Some(from + saved_registers_start(pushes, pushes.len()))
}

fn own_avatar_builder(image: &MainImage, avatar_any: usize) -> Option<usize> {
    let size = copied_size(&decode_at(image, avatar_any, AVATAR_ANY_SETUP))?;
    let tail: String = size
        .to_le_bytes()
        .iter()
        .map(|byte| format!(" {byte:02x}"))
        .collect();
    let pattern: Pattern = format!("{AVATAR_PROVIDER_CALL}{tail}").parse().ok()?;

    let found: Vec<usize> = image
        .find_all(&pattern)
        .into_iter()
        .filter_map(|site| {
            let entry = avatar_entry(image, site)?;
            let instructions: Vec<Instruction> =
                decode_at(image, entry, site + PROVIDER_CALL_BYTES - entry)
                    .into_iter()
                    .take_while(|instruction| instruction.ip() as usize <= site)
                    .collect();

            (instructions.last()?.ip() as usize == site && provides_avatars(&instructions))
                .then_some(entry)
        })
        .collect();

    only(found)
}

pub fn publish(kit: Kit) {
    if let Some(popout) = kit.popout {
        profile_popout::publish(popout);
    }

    let _ = KIT.set(kit);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FoundVtable {
    None,
    One(DynFnVtable),
    Ambiguous,
}

fn writes_register(instruction: &Instruction, target: Register) -> bool {
    instruction.op0_kind() == OpKind::Register
        && writes_its_first_operand(instruction)
        && general_register(instruction.op0_register())
            .is_some_and(|(register, _)| register == target)
}

pub fn count_slot_call(
    instructions: &[Instruction],
    is_count_name: impl Fn(usize) -> bool,
) -> Option<Instruction> {
    let calls: Vec<usize> = instructions
        .iter()
        .enumerate()
        .filter(|(_, instruction)| instruction.mnemonic() == Mnemonic::Call)
        .map(|(at, _)| at)
        .collect();

    let found = calls.iter().enumerate().filter_map(|(nth, &at)| {
        let setup = setup_of(instructions, &calls, nth);
        let window = &setup[setup.len().saturating_sub(COUNT_SETUP_WINDOW)..];

        let name = window
            .iter()
            .rev()
            .find(|instruction| writes_register(instruction, Register::RSI))?;
        let len = window
            .iter()
            .rev()
            .find(|instruction| writes_register(instruction, Register::RDX))?;

        let loads_name = name.mnemonic() == Mnemonic::Lea
            && name.is_ip_rel_memory_operand()
            && is_count_name(name.ip_rel_memory_address() as usize);
        let loads_len = sets_immediate(len, Register::EDX, COUNT_SLOT_NAME.len() as u64);

        (loads_name && loads_len).then_some(instructions[at])
    });

    only(found)
}

pub fn vtable_in(
    instructions: &[Instruction],
    vtable_at: impl Fn(usize) -> Option<DynFnVtable>,
) -> FoundVtable {
    let mut found: Vec<(usize, DynFnVtable)> = instructions
        .iter()
        .filter(|instruction| {
            instruction.mnemonic() == Mnemonic::Lea && instruction.is_ip_rel_memory_operand()
        })
        .filter_map(|instruction| {
            let at = instruction.ip_rel_memory_address() as usize;

            vtable_at(at).map(|vtable| (at, vtable))
        })
        .collect();

    found.sort_by_key(|(at, _)| *at);
    found.dedup_by_key(|(at, _)| *at);

    match found.as_slice() {
        [] => FoundVtable::None,
        [(_, vtable)] => FoundVtable::One(*vtable),
        _ => FoundVtable::Ambiguous,
    }
}

pub fn is_count_closure(instructions: &[Instruction]) -> bool {
    if instructions.last().map(Instruction::mnemonic) != Some(Mnemonic::Ret) {
        return false;
    }

    if frame_size(instructions).is_none() {
        return false;
    }

    let calls: Vec<usize> = instructions
        .iter()
        .enumerate()
        .filter(|(_, instruction)| instruction.mnemonic() == Mnemonic::Call)
        .map(|(at, _)| at)
        .collect();
    let (Some(&first_call), Some(&last_call)) = (calls.first(), calls.last()) else {
        return false;
    };

    let prologue = &instructions[..first_call];
    let Some(out_reg) = prologue
        .iter()
        .rev()
        .filter_map(register_copy)
        .find(|(dst, src)| *src == Register::RDI && KEPT_REGISTERS.contains(dst))
        .map(|(dst, _)| dst)
    else {
        return false;
    };

    let reads_data = prologue.iter().any(|instruction| {
        register_copy(instruction).is_some_and(|(_, src)| src == Register::RSI)
            || (instruction.op1_kind() == OpKind::Memory
                && instruction.memory_base() == Register::RSI
                && instruction.memory_index() == Register::None)
    });

    let last_setup = setup_of(instructions, &calls, calls.len() - 1);
    let passes_out = last_setup
        .iter()
        .rev()
        .find(|instruction| writes_register(instruction, Register::RDI))
        .and_then(register_copy)
        == Some((Register::RDI, out_reg));

    let epilogue = &instructions[last_call + 1..instructions.len() - 1];
    let returns_out = epilogue
        .iter()
        .rev()
        .find(|instruction| writes_register(instruction, Register::RAX))
        .and_then(register_copy)
        == Some((Register::RAX, out_reg));

    reads_data && passes_out && returns_out
}

fn count_closure(image: &MainImage, pill_render: usize) -> Option<usize> {
    let bytes = image
        .function_at(pill_render)
        .map_or(COUNT_SCAN_BYTES, |function| function.end - pill_render);
    let render = decode_at(image, pill_render, bytes);
    let call = count_slot_call(&render, |address| {
        image.readable(address, COUNT_SLOT_NAME.len()) == Some(COUNT_SLOT_NAME)
    })?;

    let factory = behind_thunk(image, call_target(image, &call)?);
    let factory_code = until_return(decode_at(image, factory, FACTORY_SCAN_BYTES));

    let vtable = match vtable_in(&factory_code, |at| vtable_at(image, at)) {
        FoundVtable::One(vtable) => vtable,
        FoundVtable::Ambiguous => return None,

        FoundVtable::None => {
            let inner_call = factory_code
                .iter()
                .rev()
                .find(|instruction| instruction.mnemonic() == Mnemonic::Call)?;
            let inner = behind_thunk(image, call_target(image, inner_call)?);
            let inner_code = until_return(decode_at(image, inner, FACTORY_SCAN_BYTES));

            match vtable_in(&inner_code, |at| vtable_at(image, at)) {
                FoundVtable::One(vtable) => vtable,
                FoundVtable::None | FoundVtable::Ambiguous => return None,
            }
        }
    };

    let closure = until_return(decode_at(image, vtable.call, COUNT_CLOSURE_BYTES));

    is_count_closure(&closure).then_some(vtable.call)
}

pub fn resolve(
    image: &MainImage,
    view: ViewKit,
    places: Option<Places>,
    centre: Option<usize>,
) -> Option<Kit> {
    let format = only(image.lea_references(&image.find_data(ID_FORMAT))).part("format")?;

    let ids = id_hash(&decode_up_to(image, format, HASH_BEFORE)?).part("ids")?;
    let builder = pill_builder(&decode(image.code(format, RENDER_AFTER)?, format), |at| {
        vtable_at(image, at)
    })
    .part("builder")?;

    let build = read_word(image, builder.slot)
        .filter(|target| image.is_code(*target))
        .part("build")?;
    let id_original = read_word(image, ids.slot)
        .filter(|target| image.is_code(*target))
        .part("id original")?;
    let avatar_any = avatar_any(image).part("avatar any")?;
    let count = count_closure(image, builder.closure.call);

    Some(Kit {
        ids,
        id_original,
        builder,
        build,
        count,
        avatar: own_avatar_builder(image, avatar_any)
            .or_else(|| places.and_then(|places| avatar_builder(image, places)))?,
        avatar_any,
        view,
        popout: profile_popout::resolve(image),
        centre,
    })
}

fn kit() -> Option<&'static Kit> {
    KIT.get()
}

fn is_plausible_message(id: u64) -> bool {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_millis() as u64);
    let latest = now.saturating_sub(DISCORD_EPOCH_MILLIS) + DAY_MILLIS;

    let minted = id >> TIMESTAMP_SHIFT;

    minted > 0 && minted < latest
}

pub fn normal_key(phoenix_key: &str) -> Option<&str> {
    phoenix_key
        .strip_suffix(NORMAL_SUFFIX)
        .filter(|key| !key.is_empty())
}

fn interned(name: &str) -> &'static str {
    NAMES.get(name).unwrap_or("")
}

fn snowflake(value: Option<&Value>) -> Option<u64> {
    value?.as_str()?.parse().ok()
}

fn reactors_listed(listed: &Value) -> Vec<(u64, String)> {
    listed
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|reactor| {
            Some((
                reactor.get(0)?.as_str()?.parse().ok()?,
                reactor.get(1)?.as_str()?.to_owned(),
            ))
        })
        .collect()
}

pub fn parse_answer(answer: &Value) -> HashMap<u64, Answered> {
    answer
        .get("messages")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|entry| {
            let message = entry.get(0)?.as_str()?.parse().ok()?;
            let reactions = entry
                .get(1)?
                .as_array()?
                .iter()
                .filter_map(|reaction| {
                    Some((
                        reaction.get(0)?.as_str()?.to_owned(),
                        reactors_listed(reaction.get(1)?),
                    ))
                })
                .collect();

            Some((
                message,
                Answered {
                    reactions,
                    channel: snowflake(entry.get(2)),
                    guild: snowflake(entry.get(3)),
                },
            ))
        })
        .collect()
}

fn question(asked: &[u64]) -> String {
    let mut question = who_reacted::REACTORS.to_owned();

    for id in asked {
        question.push(' ');
        question.push_str(&id.to_string());
    }

    question
}

fn apply(known: &mut Known, asked: &[u64], answer: &Value) -> bool {
    let answered = parse_answer(answer);
    let before: Vec<_> = asked
        .iter()
        .map(|id| known.reactors.get(id).cloned().unwrap_or_default())
        .collect();

    if answer.is_null() {
        known.reactors.clear();
        known.places.clear();
    }

    for id in asked {
        match answered.get(id) {
            Some(answer) => {
                let reactions = answer
                    .reactions
                    .iter()
                    .map(|(key, reactors)| {
                        let reactors = reactors
                            .iter()
                            .map(|(user, name)| Reactor {
                                id: *user,
                                name: interned(name),
                            })
                            .collect();

                        (key.clone(), reactors)
                    })
                    .collect();

                known.reactors.insert(*id, reactions);
                known.places.insert(
                    *id,
                    Place {
                        guild: answer.guild,
                        channel: answer.channel,
                        message: Some(*id),
                    },
                );
            }

            None => {
                known.reactors.remove(id);
                known.places.remove(id);
            }
        }
    }

    asked
        .iter()
        .zip(before)
        .any(|(id, before)| known.reactors.get(id).cloned().unwrap_or_default() != before)
}

impl Source for MessageReactors {
    fn name(&self) -> &'static str {
        "reactors"
    }

    fn due(&self, now: Instant) -> Option<Due> {
        KNOWN.lock().as_ref()?.due(main_thread::available(), now)
    }

    fn question(&self, now: Instant) -> Option<Request> {
        let mut known = KNOWN.lock();

        let known = known.get_or_insert_with(Known::default);

        known.begin(now).then(|| Request::Query {
            plugin: who_reacted::ID.to_owned(),
            question: question(&known.asked),
        })
    }

    fn answered(&self, now: Instant, response: Response) -> Answer {
        let Response::Answer { answer } = response else {
            return Answer::NotUnderstood;
        };

        let mut known = KNOWN.lock();

        let known = known.get_or_insert_with(Known::default);
        let asked = std::mem::take(&mut known.asked);

        known.schedule.answered(now);

        if apply(known, &asked, &answer) {
            Answer::Changed
        } else {
            Answer::Unchanged
        }
    }

    fn failed(&self, now: Instant) -> bool {
        let mut known = KNOWN.lock();

        let known = known.get_or_insert_with(Known::default);

        for message in std::mem::take(&mut known.asked) {
            known.want(message);
        }

        known.schedule.failed(now)
    }
}

fn reactors_of(drawn: &Drawn) -> Vec<Reactor> {
    settle_owed_redraw();

    let (reactors, is_news) = {
        let mut known = KNOWN.lock();

        let known = known.get_or_insert_with(Known::default);
        let reactors = known.reactors_on(drawn.message, &drawn.key);
        let is_news = known.want(drawn.message);

        known.drew(
            drawn.message,
            &drawn.key,
            !reactors.is_empty(),
            Instant::now(),
        );

        (reactors, is_news)
    };

    if is_news {
        nudge(&MESSAGE_REACTORS);
    }

    reactors
}

fn avatar_element(kit: &Kit, reactor: Reactor, message: u64, app: *mut c_void) -> Box<Scratch> {
    let mut avatar = Scratch::new();
    let mut element = Scratch::new();
    let mut button = Scratch::new();

    function::<AvatarFn>(kit.avatar)(
        avatar.at(),
        reactor.id,
        NO_GUILD,
        0,
        reactor.name.as_ptr(),
        reactor.name.len(),
        SMALLEST_AVATAR,
        NO_FLAG,
        NO_FLAG,
        SET_FLAG,
        SET_FLAG,
        app,
    );
    function::<RestyleFn>(kit.avatar_any)(element.at(), avatar.at());

    if kit.popout.is_some() && clickable(element.at(), reactor.id, message, button.at()) {
        return button;
    }

    element
}

fn pill_at(data: *const u8) -> Option<Pill> {
    PILLS.lock().as_ref()?.get(&(data as usize)).cloned()
}

fn pending_for(data: *const u8) -> Option<PendingPill> {
    let pill = pill_at(data)?;
    let reactors = reactors_of(&pill.drawn);

    (!reactors.is_empty()).then_some(PendingPill {
        message: pill.drawn.message,
        app: pill.app,
        reactors,
    })
}

fn build_avatars(kit: &Kit, pending: &PendingPill) -> Vec<Box<Scratch>> {
    pending
        .reactors
        .iter()
        .map(|&reactor| avatar_element(kit, reactor, pending.message, pending.app as *mut c_void))
        .collect()
}

fn row(kit: &Kit, out: &mut Box<Scratch>, spare: &mut Box<Scratch>) {
    let picks = kit.view.picks;

    function::<MakeFn>(picks.div)(spare.at(), picks.location as *const c_void);
    function::<RestyleFn>(picks.column[0])(out.at(), spare.at());

    if let Some(centre) = kit.centre {
        function::<RestyleFn>(centre)(spare.at(), out.at());
        std::mem::swap(out, spare);
    }
}

fn avatar_cell(kit: &Kit, avatar: *mut u8, [before, after]: [f32; 2], out: *mut u8) {
    let picks = kit.view.picks;

    let mut first = Scratch::new();
    let mut second = Scratch::new();

    row(kit, &mut first, &mut second);

    if let Some(flex) = kit.view.flex {
        function::<RestyleFn>(flex.gutter)(second.at(), first.at());
        std::mem::swap(&mut first, &mut second);
        flex.padding
            .write_rems(first.at(), [0.0, after, 0.0, before]);
    }

    function::<ChildFn>(picks.child)(second.at(), first.at(), avatar);
    function::<RestyleFn>(kit.view.into_any)(out, second.at());
}

pub fn cell_gaps(index: usize, count: usize) -> [f32; 2] {
    let before = if index == 0 { 0.0 } else { AVATAR_GAP_REMS };
    let after = if index + 1 == count {
        AVATAR_GAP_REMS
    } else {
        0.0
    };

    [before, after]
}

fn assemble_after(kit: &Kit, pill: *mut u8, mut avatars: Vec<Box<Scratch>>, out: *mut u8) {
    let picks = kit.view.picks;

    let mut current = Scratch::new();
    let mut spare = Scratch::new();

    row(kit, &mut current, &mut spare);
    function::<ChildFn>(picks.child)(spare.at(), current.at(), pill);
    std::mem::swap(&mut current, &mut spare);

    let count = avatars.len();

    for (index, avatar) in avatars.iter_mut().enumerate() {
        let mut cell = Scratch::new();

        avatar_cell(kit, avatar.at(), cell_gaps(index, count), cell.at());
        function::<ChildFn>(picks.child)(spare.at(), current.at(), cell.at());
        std::mem::swap(&mut current, &mut spare);
    }

    function::<RestyleFn>(kit.view.into_any)(out, current.at());
}

fn assemble_before(kit: &Kit, mut avatars: Vec<Box<Scratch>>, count_el: *mut u8, out: *mut u8) {
    let picks = kit.view.picks;

    let mut current = Scratch::new();
    let mut spare = Scratch::new();

    row(kit, &mut current, &mut spare);

    let total = avatars.len();

    for (index, avatar) in avatars.iter_mut().enumerate() {
        let mut cell = Scratch::new();

        avatar_cell(kit, avatar.at(), cell_gaps(index, total), cell.at());
        function::<ChildFn>(picks.child)(spare.at(), current.at(), cell.at());
        std::mem::swap(&mut current, &mut spare);
    }

    function::<ChildFn>(picks.child)(spare.at(), current.at(), count_el);
    std::mem::swap(&mut current, &mut spare);

    function::<RestyleFn>(kit.view.into_any)(out, current.at());
}

fn note_id(hasher: *const u8, text: *const u8, len: usize) {
    let Some(kit) = kit() else {
        return;
    };

    let frame = hasher.wrapping_sub(kit.ids.hasher as usize);
    let message = unsafe {
        frame
            .wrapping_add(kit.ids.message as usize)
            .cast::<u64>()
            .read_unaligned()
    };

    let readable = is_plausible_message(message) && !text.is_null() && len <= KEY_LEN_LIMIT;
    let phoenix_key = readable
        .then(|| std::str::from_utf8(unsafe { std::slice::from_raw_parts(text, len) }))
        .and_then(Result::ok);

    *PENDING.lock() = phoenix_key.and_then(normal_key).map(|key| Drawn {
        message,
        key: key.to_owned(),
    });
}

extern "C-unwind" fn id_detour(hasher: *mut u8, text: *const u8, len: usize) -> usize {
    let original = ID_ORIGINAL.get();

    let _ = catch_unwind(AssertUnwindSafe(|| note_id(hasher, text, len)));

    original(hasher, text, len)
}

fn note_pill(closure: *const usize, app: usize) {
    let Some(drawn) = PENDING.lock().take() else {
        return;
    };
    let Some(kit) = kit() else {
        return;
    };

    let (rc, vtable) = unsafe { (closure.read(), closure.add(1).read()) };

    if vtable != kit.builder.vtable || rc == 0 || app == 0 {
        return;
    }

    let mut pills = PILLS.lock();

    let pills = pills.get_or_insert_with(HashMap::new);

    if pills.len() >= PILLS_KEPT {
        pills.clear();
    }

    pills.insert(rc + kit.builder.closure.value_offset(), Pill { drawn, app });
}

extern "C-unwind" fn build_detour(
    out: usize,
    view: usize,
    state: usize,
    first: usize,
    second: usize,
    closure: *const usize,
    app: usize,
) -> usize {
    let original = BUILD_ORIGINAL.get();

    let _ = catch_unwind(AssertUnwindSafe(|| note_pill(closure, app)));

    original(out, view, state, first, second, closure, app)
}

extern "C-unwind" fn render_detour(
    out: *mut u8,
    data: *const u8,
    window: *mut c_void,
    cx: *mut c_void,
) -> *mut u8 {
    let original = RENDER_ORIGINAL.get();

    let Some(kit) = kit() else {
        return original(out, data, window, cx);
    };

    let pending = catch_unwind(AssertUnwindSafe(|| pending_for(data)))
        .ok()
        .flatten();

    if COUNT_ORIGINAL.is_set() {
        return with_pending(pending, || original(out, data, window, cx));
    }

    let Some(pending) = pending else {
        return original(out, data, window, cx);
    };

    let avatars =
        catch_unwind(AssertUnwindSafe(|| build_avatars(kit, &pending))).unwrap_or_default();

    if avatars.is_empty() {
        return original(out, data, window, cx);
    }

    let mut pill = Scratch::new();

    original(pill.at(), data, window, cx);

    let _ = catch_unwind(AssertUnwindSafe(|| {
        assemble_after(kit, pill.at(), avatars, out);
    }));

    out
}

extern "C-unwind" fn count_detour(
    out: *mut u8,
    data: *const u8,
    window: *mut c_void,
    cx: *mut c_void,
) -> *mut u8 {
    let original = COUNT_ORIGINAL.get();

    let Some(kit) = kit() else {
        return original(out, data, window, cx);
    };

    let avatars = catch_unwind(AssertUnwindSafe(|| {
        take_pending().map(|pending| build_avatars(kit, &pending))
    }))
    .ok()
    .flatten()
    .unwrap_or_default();

    if avatars.is_empty() {
        return original(out, data, window, cx);
    }

    let mut count = Scratch::new();

    original(count.at(), data, window, cx);

    let _ = catch_unwind(AssertUnwindSafe(|| {
        assemble_before(kit, avatars, count.at(), out);
    }));

    out
}

pub struct ReactionIds;

impl Hook for ReactionIds {
    fn id(&self) -> &'static str {
        HookName::ReactionIds.id()
    }

    fn name(&self) -> Option<HookName> {
        Some(HookName::ReactionIds)
    }

    fn summary(&self) -> &'static str {
        "notes the message and emoji of each reaction pill as the reaction bar names it (Who \
         Reacted)"
    }

    fn requires(&self) -> &'static [Need] {
        &[Need::Kit(KitId::Reactions)]
    }

    fn locate(&self, _image: &MainImage, kits: &Kits, _found: &mut Found) -> Located {
        kits.reactions
            .map_or(Located::NotFound, |kit| Located::At(kit.ids.site))
    }

    unsafe fn install(
        &self,
        target: *mut u8,
        _kits: &Kits,
        _found: &Found,
    ) -> Result<InlineHook, HookError> {
        let Some(kit) = kit() else {
            return Err(HookError::Unresolved { ip: target as u64 });
        };

        ID_ORIGINAL.set(kit.id_original);

        let hook = unsafe { InlineHook::redirect_call(target, id_detour as *const u8) }?;

        IDS_SEEN.store(true, Ordering::Release);

        Ok(hook)
    }
}

pub struct ReactionPills;

impl Hook for ReactionPills {
    fn id(&self) -> &'static str {
        HookName::ReactionPills.id()
    }

    fn name(&self) -> Option<HookName> {
        Some(HookName::ReactionPills)
    }

    fn summary(&self) -> &'static str {
        "ties each reaction pill's view to the message and emoji it draws (Who Reacted)"
    }

    fn requires(&self) -> &'static [Need] {
        &[Need::Kit(KitId::Reactions)]
    }

    fn locate(&self, _image: &MainImage, kits: &Kits, _found: &mut Found) -> Located {
        kits.reactions
            .map_or(Located::NotFound, |kit| Located::At(kit.builder.site))
    }

    unsafe fn install(
        &self,
        target: *mut u8,
        _kits: &Kits,
        _found: &Found,
    ) -> Result<InlineHook, HookError> {
        let Some(kit) = kit() else {
            return Err(HookError::Unresolved { ip: target as u64 });
        };

        BUILD_ORIGINAL.set(kit.build);

        let hook = unsafe { InlineHook::redirect_call(target, build_detour as *const u8) }?;

        PILLS_SEEN.store(true, Ordering::Release);

        Ok(hook)
    }
}

pub struct ReactionAvatars;

impl Hook for ReactionAvatars {
    fn id(&self) -> &'static str {
        HookName::ReactionAvatars.id()
    }

    fn name(&self) -> Option<HookName> {
        Some(HookName::ReactionAvatars)
    }

    fn summary(&self) -> &'static str {
        "draws the avatars of the first people who reacted with each emoji inside its reaction \
         pill, falling back to right after it (Who Reacted)"
    }

    fn requires(&self) -> &'static [Need] {
        &[
            Need::Kit(KitId::Reactions),
            Need::Hook(HookName::ReactionIds),
            Need::Hook(HookName::ReactionPills),
        ]
    }

    fn locate(&self, _image: &MainImage, kits: &Kits, _found: &mut Found) -> Located {
        kits.reactions.map_or(Located::NotFound, |kit| {
            Located::At(kit.builder.closure.call)
        })
    }

    unsafe fn install(
        &self,
        target: *mut u8,
        _kits: &Kits,
        _found: &Found,
    ) -> Result<InlineHook, HookError> {
        if kit().is_none() {
            return Err(HookError::Unresolved { ip: target as u64 });
        }

        let hook = unsafe {
            InlineHook::install_with(target, render_detour as *const u8, |trampoline| {
                RENDER_ORIGINAL.set(trampoline as usize);
            })
        }?;

        Ok(hook)
    }
}

pub struct ReactionPillCount;

impl Hook for ReactionPillCount {
    fn id(&self) -> &'static str {
        "reaction-pill-count"
    }

    fn summary(&self) -> &'static str {
        "inserts each reaction pill's reactor avatars before its count inside the pill (Who \
         Reacted)"
    }

    fn requires(&self) -> &'static [Need] {
        &[
            Need::Kit(KitId::Reactions),
            Need::Hook(HookName::ReactionIds),
            Need::Hook(HookName::ReactionPills),
            Need::Hook(HookName::ReactionAvatars),
        ]
    }

    fn locate(&self, _image: &MainImage, kits: &Kits, _found: &mut Found) -> Located {
        kits.reactions
            .and_then(|kit| kit.count)
            .map_or(Located::NotFound, Located::At)
    }

    unsafe fn install(
        &self,
        target: *mut u8,
        _kits: &Kits,
        _found: &Found,
    ) -> Result<InlineHook, HookError> {
        if kit().is_none() {
            return Err(HookError::Unresolved { ip: target as u64 });
        }

        let hook = unsafe {
            InlineHook::install_with(target, count_detour as *const u8, |trampoline| {
                COUNT_ORIGINAL.set(trampoline as usize);
            })
        }?;

        Ok(hook)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn bytes(hex: &str) -> Vec<u8> {
        hex.split_whitespace()
            .map(|byte| u8::from_str_radix(byte, 16).unwrap())
            .collect()
    }

    const HASH_AT: usize = 0x0ce5_81f1;
    const HASH: &str = "66 0f ef c0 66 0f 7f 84 24 e0 01 00 00 48 8d 05 7b dc 98 f4 48 89 84 24 f0 01 00 00 \
         48 b8 89 6c 4e ec 98 fa 2e 08 48 89 84 24 f8 01 00 00 c6 84 24 00 02 00 00 00 48 c7 \
         84 24 10 02 00 00 00 00 00 00 c7 84 24 18 02 00 00 00 00 00 00 48 8d bc 24 e8 05 00 \
         00 48 89 de ff 15 e1 2f f5 0c 48 8b b4 24 08 01 00 00 48 8b 94 24 10 01 00 00 48 8d \
         bc 24 e0 01 00 00 ff 15 43 4c f4 0c 48 8d bc 24 e0 01 00 00 be ff 00 00 00 ff 15 48 \
         4c f4 0c 83 bc 24 18 02 00 00 01 75 17 48 8b 94 24 10 02 00 00 48 8b 5c 24 08 4c 8b \
         b4 24 b8 05 00 00 eb 4a 80 bc 24 00 02 00 00 00 48 8b 5c 24 08 4c 8b b4 24 b8 05 00 \
         00 74 2b 48 8b 8c 24 f8 01 00 00 48 33 8c 24 e0 01 00 00 48 8b 84 24 e8 01 00 00 48 \
         8b 94 24 f0 01 00 00 48 33 02 48 f7 e1 48 31 c2 eb 08 48 8b 94 24 f8 01 00 00 c6 84 \
         24 78 06 00 00 18";
    const AVATAR_AT: usize = 0x12b8_f7b4;
    const AVATAR: &str = "55 41 57 41 56 41 55 41 54 53 48 81 ec a8 01 00 00 4d 89 ce 4d 89 c5 49 89 cc 48 89 \
         d5 48 89 f3 49 89 ff 48 8b bc 24 08 02 00 00 ff 15 93 4e 21 07 48 85 c0 74 70 8a 8c \
         24 f0 01 00 00 8a 94 24 e8 01 00 00 44 0f b6 d1 44 0f b6 da 4c 89 3c 24 44 0f b6 bc \
         24 e0 01 00 00 48 8d 7c 24 20 48 89 de 48 89 ea 4c 89 e1 4d 89 e8 4d 89 f1 ff b4 24 \
         08 02 00 00 ff b4 24 08 02 00 00 ff b4 24 08 02 00 00 41 52 41 53 41 57 4c 8b 7c 24 \
         30 ff 90 c8 02 00 00";
    const AVATAR_ANY: &str =
        "53 48 81 ec e0 04 00 00 48 89 fb 48 8d bc 24 30 03 00 00 ba 80 01 00 00";
    const BUILDER_AT: usize = 0x0cf1_e0db;
    const BUILDER: &str = "48 8b 44 24 30 48 89 84 24 00 07 00 00 48 8b 84 24 20 02 00 00 4c 8d \
         bc 24 08 07 00 00 49 89 47 10 0f 10 84 24 10 02 00 00 41 0f 11 07 4c 89 b4 24 10 02 00 00 \
         48 8d 05 e1 ab 1a 0b 48 89 84 24 18 02 00 00 48 8b 44 24 60 48 89 84 24 20 02 00 00 48 89 \
         9c 24 28 02 00 00 48 89 ac 24 30 02 00 00 48 83 ec 08 48 8d bc 24 e0 0b 00 00 48 8b 74 24 \
         10 48 8d 94 24 08 07 00 00 48 8b 8c 24 80 00 00 00 4d 89 e0 4d 89 e9 ff b4 24 28 0e 00 00 \
         ff 15 50 5e a8 0b";
    const PILL_VTABLE: usize = 0x180c_8cf8;
    const PILL_WORDS: [usize; 6] = [0x0cdc_5d89, 0x2c8, 8, 0x0ce9_9dc1, 0x0ce8_6cb5, 0x0ce8_6cb5];

    fn is_code(address: usize) -> bool {
        (0x0a9f_5a40..0x17f1_deb0).contains(&address)
    }

    fn pill_vtable(at: usize) -> Option<DynFnVtable> {
        (at == PILL_VTABLE)
            .then(|| DynFnVtable::from_words(PILL_WORDS, is_code))
            .flatten()
    }

    #[test]
    fn the_pill_id_hashes_the_message_and_then_the_emoji_key() {
        let before = decode(&bytes(HASH), HASH_AT);

        assert_eq!(
            id_hash(&before),
            Some(IdHash {
                site: 0x0ce5_8267,
                slot: 0x19d9_ceb0,
                hasher: 0x1e0,
                message: 0x5e8,
            })
        );
    }

    #[test]
    fn a_hash_that_is_not_of_a_str_is_refused() {
        let mut code = bytes(HASH);

        let terminator = code
            .windows(5)
            .position(|window| window == bytes("be ff 00 00 00"))
            .unwrap();

        code[terminator + 1] = 0x01;

        assert_eq!(id_hash(&decode(&code, HASH_AT)), None);
    }

    #[test]
    fn a_key_read_without_its_length_is_refused() {
        let mut code = bytes(HASH);

        let length = code
            .windows(8)
            .position(|window| window == bytes("48 8b 94 24 10 01 00 00"))
            .unwrap();

        code[length + 4] = 0x18;

        assert_eq!(id_hash(&decode(&code, HASH_AT)), None);
    }

    #[test]
    fn the_avatar_builder_asks_the_app_for_a_provider_with_every_argument() {
        let builder = decode(&bytes(AVATAR), AVATAR_AT);

        assert!(provides_avatars(&builder));
        assert!(!provides_avatars(&builder[..builder.len() - 1]));
        assert_eq!(copied_size(&decode(&bytes(AVATAR_ANY), 0)), Some(0x180));
    }

    #[test]
    fn a_builder_reading_another_stack_argument_is_not_the_avatar_s() {
        let mut code = bytes(AVATAR);

        let app = code
            .windows(8)
            .position(|window| window == bytes("48 8b bc 24 08 02 00 00"))
            .unwrap();

        code[app + 4] = 0x00;

        assert!(!provides_avatars(&decode(&code, AVATAR_AT)));
    }

    #[test]
    fn the_pill_view_is_built_with_the_closure_vtable_before_it() {
        let render = decode(&bytes(BUILDER), BUILDER_AT);

        let found = pill_builder(&render, pill_vtable).unwrap();

        assert_eq!(found.site, 0x0cf1_e16a);
        assert_eq!(found.slot, 0x189a_3fc0);
        assert_eq!(found.vtable, PILL_VTABLE);
        assert_eq!(found.closure.call, 0x0ce8_6cb5);
        assert_eq!(found.closure.size, 0x2c8);
        assert_eq!(found.closure.value_offset(), 0x10);
    }

    #[test]
    fn a_builder_without_a_closure_vtable_is_not_taken() {
        let render = decode(&bytes(BUILDER), BUILDER_AT);

        assert_eq!(pill_builder(&render, |_| None), None);
    }

    #[test]
    fn only_closure_vtables_count() {
        let mut location = PILL_WORDS;

        location[0] = 0x0190_0000;

        assert!(DynFnVtable::from_words(PILL_WORDS, is_code).is_some());
        assert!(DynFnVtable::from_words(location, is_code).is_none());
        assert!(DynFnVtable::from_words([PILL_WORDS[0], 0x2c8, 8, 1, 2, 3], is_code).is_none());
    }

    #[test]
    fn only_normal_reaction_keys_are_drawn() {
        assert_eq!(normal_key("🔥-n"), Some("🔥"));
        assert_eq!(
            normal_key("1170742034478370836-n"),
            Some("1170742034478370836")
        );
        assert_eq!(normal_key("🔥-b"), None);
        assert_eq!(normal_key("-n"), None);
    }

    #[test]
    fn an_answer_lists_each_reaction_s_reactors() {
        let answer = json!({ "messages": [
            ["9", [["🔥", [["7", "Alice"], ["8", ""]]], ["42", [["8", "Bob"]]]], "50", "70"],
            ["10", [], "51", null],
            ["11", []]
        ] });

        let parsed = parse_answer(&answer);

        assert_eq!(
            parsed[&9],
            Answered {
                reactions: vec![
                    (
                        "🔥".to_owned(),
                        vec![(7, "Alice".to_owned()), (8, String::new())]
                    ),
                    ("42".to_owned(), vec![(8, "Bob".to_owned())]),
                ],
                channel: Some(50),
                guild: Some(70),
            }
        );
        assert_eq!(
            parsed[&10],
            Answered {
                reactions: Vec::new(),
                channel: Some(51),
                guild: None,
            }
        );
        assert_eq!(parsed[&11], Answered::default());
        assert!(parse_answer(&Value::Null).is_empty());
    }

    #[test]
    fn each_pill_gets_only_its_own_reactors() {
        let mut known = Known::default();

        apply(
            &mut known,
            &[9],
            &json!({ "messages": [
                ["9", [["🔥", [["7", "Alice"]]], ["🐸", [["8", "Bob"]]]], "50", null]
            ] }),
        );

        assert_eq!(
            known.reactors_on(9, "🔥"),
            vec![Reactor {
                id: 7,
                name: "Alice",
            }]
        );
        assert_eq!(
            known.reactors_on(9, "🐸"),
            vec![Reactor { id: 8, name: "Bob" }]
        );
        assert!(known.reactors_on(9, "👍").is_empty());
        assert!(known.reactors_on(10, "🔥").is_empty());
    }

    #[test]
    fn a_pill_drawn_without_reactors_is_asked_about_until_they_arrive() {
        let start = Instant::now();
        let mut known = Known::default();

        known.drew(9, "🔥", false, start);
        known.drew(10, "🔥", true, start);

        assert!(known.begin(start));
        assert_eq!(known.asked, [9]);
        assert!(!apply(&mut known, &[9], &json!({ "messages": [] })));

        known.schedule.answered(start);

        assert_eq!(
            known.due(true, start),
            Some(Due::calmly(start + WATCH_PACE.fresh_for))
        );
        assert_eq!(known.due(false, start), None);

        let arrived = json!({ "messages": [["9", [["🔥", [["7", "Alice"]]]], "50", null]] });

        assert!(apply(&mut known, &[9], &arrived));
        assert!(!apply(&mut known, &[9], &arrived));

        known.drew(9, "🔥", true, start);

        assert_eq!(known.due(true, start), None);
    }

    #[test]
    fn a_pill_whose_reactors_never_come_is_given_up() {
        let start = Instant::now();
        let mut known = Known::default();

        known.drew(9, "🔥", false, start);
        known.drew(9, "🔥", false, start + WAIT_AT_MOST / 2);

        assert!(known.is_waiting(start + WAIT_AT_MOST / 2));
        assert!(!known.is_waiting(start + WAIT_AT_MOST));
        assert!(!known.begin(start + WAIT_AT_MOST));
    }

    #[test]
    fn pills_drawn_together_make_one_question() {
        let now = Instant::now();
        let mut known = Known::default();

        assert!(known.want(9));
        assert!(!known.want(10));
        assert!(!known.want(9));
        assert_eq!(known.due(true, now), Some(Due::calmly(now)));
        assert!(known.begin(now));
        assert_eq!(known.asked, [9, 10]);
        assert_eq!(known.due(true, now), None);
    }

    #[test]
    fn turning_the_plugin_off_takes_drawn_reactors_away() {
        let mut known = Known::default();
        let answer = json!({ "messages": [["9", [["🔥", [["7", "Alice"]]]], "50", null]] });

        assert!(apply(&mut known, &[9], &answer));
        assert!(apply(&mut known, &[9], &Value::Null));
        assert!(known.reactors_on(9, "🔥").is_empty());
    }

    #[test]
    fn avatars_sit_against_their_pill_and_keep_the_gap_before_the_next() {
        assert_eq!(cell_gaps(0, 1), [0.0, AVATAR_GAP_REMS]);
        assert_eq!(cell_gaps(0, 3), [0.0, 0.0]);
        assert_eq!(cell_gaps(1, 3), [AVATAR_GAP_REMS, 0.0]);
        assert_eq!(cell_gaps(2, 3), [AVATAR_GAP_REMS, AVATAR_GAP_REMS]);
    }

    #[test]
    fn only_real_message_ids_are_read() {
        assert!(is_plausible_message(1_581_748_798_986_649_895));
        assert!(!is_plausible_message(0x7));
        assert!(!is_plausible_message(u64::MAX));
    }

    const COUNT_CALL_AT: usize = 0x0d15_47cf;
    const COUNT_NAME_AT: usize = 0x0196_32bf;
    const COUNT_CALL: &str = "48 8d 35 e9 ea 80 f4 48 8d bc 24 e0 07 00 00 48 8d 8c 24 e0 01 00 00 \
         ba 05 00 00 00 ff 15 57 f2 48 0e";
    const COUNT_CLOSURE_204_AT: usize = 0x0d13_c9a7;
    const COUNT_CLOSURE_204: &str = "55 41 57 41 56 53 48 81 ec 98 00 00 00 49 89 f6 48 89 fb 4c \
         8b 7e 50 48 8d 7c 24 30 e8 51 e3 0c 00 41 8a 6e 6c 49 8d 76 28 48 8d 7c 24 08 e8 3f e3 \
         0c 00 41 8b 56 68 49 83 c6 58 48 8d 7c 24 58 48 8d 74 24 08 4c 89 f1 ff 15 ab 9e 4a 0e \
         48 8d 15 c4 0c b4 0d 48 8d 7c 24 08 48 8d 74 24 58 ff 15 54 48 42 0e 40 0f b6 d5 48 8d \
         74 24 30 48 8d 4c 24 08 48 89 df 41 ff d7 48 89 d8 48 81 c4 98 00 00 00 5b 41 5e 41 5f \
         5d c3";
    const COUNT_CLOSURE_276_AT: usize = 0x0d6e_c51e;
    const COUNT_CLOSURE_276: &str = "55 41 57 41 56 53 48 81 ec b8 00 00 00 49 89 f6 48 89 fb 4c \
         8b 7e 10 48 83 c6 18 48 8d 7c 24 08 e8 d1 48 0c 00 41 8a 6e 6c 49 8d 76 40 48 8d 7c 24 \
         30 e8 bf 48 0c 00 41 8b 56 68 48 8d 7c 24 78 48 8d 74 24 30 4c 89 f1 ff 15 2c 57 09 10 \
         41 8a 46 6d 48 8d 7c 24 78 88 47 3c 0f 10 07 0f 10 4f 10 0f 10 57 20 48 8d 74 24 30 0f \
         29 06 0f 29 4e 10 0f 29 56 20 48 8b 47 30 48 89 46 30 8b 47 38 89 46 38 8a 47 3c 88 46 \
         3c 0f b7 47 3d 66 89 46 3d 8a 47 3f 88 46 3f 48 8d 15 6c 18 6d 0f ff 15 de 56 09 10 40 \
         0f b6 d5 48 8d 74 24 08 48 8d 4c 24 78 48 89 df 41 ff d7 48 89 d8 48 81 c4 b8 00 00 00 \
         5b 41 5e 41 5f 5d c3";
    const FACTORY_TAIL_AT: usize = 0x0d0c_1112;
    const FACTORY_TAIL: &str = "4c 8d 05 97 6b bb 0d 4c 89 f7 4c 89 e6 4c 89 fa 48 89 e9 4d 89 e9 \
         ff 15 6a fb 4a 0e 4c 89 f0 48 81 c4 08 01 00 00 5b 41 5c 41 5d 41 5e 41 5f 5d c3";
    const COUNT_VTABLE_AT: usize = 0x1ac7_7cb0;
    const COUNT_VTABLE_WORDS: [usize; 6] =
        [0x0d0a_3a1c, 0x70, 8, 0x0d16_ac17, 0x0d13_c9a7, 0x0d13_c9a7];

    fn count_vtable(at: usize) -> Option<DynFnVtable> {
        (at == COUNT_VTABLE_AT)
            .then(|| DynFnVtable::from_words(COUNT_VTABLE_WORDS, is_code))
            .flatten()
    }

    #[test]
    fn the_count_slot_call_is_found_by_its_name_and_length() {
        let code = decode(&bytes(COUNT_CALL), COUNT_CALL_AT);

        let call = count_slot_call(&code, |at| at == COUNT_NAME_AT).unwrap();

        assert_eq!(call.ip() as usize, 0x0d15_47eb);
        assert_eq!(slot_call(&call), Some(0x1b5e_3a48));
    }

    #[test]
    fn a_count_slot_call_with_another_length_or_duplicate_is_refused() {
        let mut wrong_len = bytes(COUNT_CALL);

        let imm = wrong_len
            .windows(5)
            .position(|window| window == bytes("ba 05 00 00 00"))
            .unwrap();

        wrong_len[imm + 1] = 0x06;

        assert_eq!(
            count_slot_call(&decode(&wrong_len, COUNT_CALL_AT), |at| {
                at == COUNT_NAME_AT
            }),
            None
        );

        let one = decode(&bytes(COUNT_CALL), COUNT_CALL_AT);
        let mut two = one.clone();

        two.extend(one);

        assert_eq!(count_slot_call(&two, |at| at == COUNT_NAME_AT), None);
    }

    #[test]
    fn a_count_slot_call_whose_name_register_is_overwritten_is_refused() {
        let mut code = bytes(COUNT_CALL);

        let call_at = code.len() - 6;

        code.splice(call_at..call_at, bytes("48 89 fe"));

        let decoded = decode(&code, COUNT_CALL_AT);

        assert_eq!(count_slot_call(&decoded, |at| at == COUNT_NAME_AT), None);
    }

    #[test]
    fn the_count_slot_factory_holds_one_closure_vtable() {
        let tail = decode(&bytes(FACTORY_TAIL), FACTORY_TAIL_AT);

        assert_eq!(
            vtable_in(&tail, count_vtable),
            FoundVtable::One(DynFnVtable {
                size: 0x70,
                align: 8,
                call: 0x0d13_c9a7,
            })
        );
        assert_eq!(vtable_in(&tail, |_| None), FoundVtable::None);

        let mut both = tail.clone();

        both.extend(decode(&bytes(FACTORY_TAIL), FACTORY_TAIL_AT + 0x100));

        assert_eq!(
            vtable_in(&both, |at| {
                (at == COUNT_VTABLE_AT || at == COUNT_VTABLE_AT + 0x100)
                    .then(|| DynFnVtable::from_words(COUNT_VTABLE_WORDS, is_code))
                    .flatten()
            }),
            FoundVtable::Ambiguous
        );
    }

    #[test]
    fn count_closures_match_the_sret_layout_and_mismatches_are_refused() {
        let closure_204 = decode(&bytes(COUNT_CLOSURE_204), COUNT_CLOSURE_204_AT);
        let closure_276 = decode(&bytes(COUNT_CLOSURE_276), COUNT_CLOSURE_276_AT);

        assert!(is_count_closure(&closure_204));
        assert!(is_count_closure(&closure_276));
        assert!(!is_count_closure(&closure_204[..closure_204.len() - 1]));

        let mut wrong_ret = bytes(COUNT_CLOSURE_204);

        let mov_rax_rbx = wrong_ret
            .windows(3)
            .position(|window| window == bytes("48 89 d8"))
            .unwrap();

        wrong_ret[mov_rax_rbx + 2] = 0xc0;

        assert!(!is_count_closure(&decode(&wrong_ret, COUNT_CLOSURE_204_AT)));

        let mut wrong_out = bytes(COUNT_CLOSURE_204);

        let mov_rdi_rbx = wrong_out
            .windows(3)
            .position(|window| window == bytes("48 89 df"))
            .unwrap();

        wrong_out[mov_rdi_rbx + 2] = 0xf7;

        assert!(!is_count_closure(&decode(&wrong_out, COUNT_CLOSURE_204_AT)));

        let mut no_data = bytes(COUNT_CLOSURE_204);

        let mov_r14_rsi = no_data
            .windows(3)
            .position(|window| window == bytes("49 89 f6"))
            .unwrap();

        no_data[mov_r14_rsi..mov_r14_rsi + 3].copy_from_slice(&[0x90, 0x90, 0x90]);

        let mov_r15_rsi = no_data
            .windows(4)
            .position(|window| window == bytes("4c 8b 7e 50"))
            .unwrap();

        no_data[mov_r15_rsi..mov_r15_rsi + 4].copy_from_slice(&[0x90, 0x90, 0x90, 0x90]);

        assert!(!is_count_closure(&decode(&no_data, COUNT_CLOSURE_204_AT)));
    }

    fn pending(message: u64, user: u64) -> PendingPill {
        PendingPill {
            message,
            app: 0x1234,
            reactors: vec![Reactor {
                id: user,
                name: "Alice",
            }],
        }
    }

    #[test]
    fn pending_pill_state_is_taken_once_and_cleared_after_render() {
        assert_eq!(take_pending(), None);

        with_pending(Some(pending(9, 7)), || {
            assert_eq!(take_pending(), Some(pending(9, 7)));
            assert_eq!(take_pending(), None);
        });

        assert_eq!(take_pending(), None);

        with_pending(Some(pending(10, 8)), || {
            assert_eq!(take_pending(), Some(pending(10, 8)));
        });

        assert_eq!(take_pending(), None);
    }

    #[test]
    fn nested_and_empty_renders_keep_each_pill_s_own_reactors() {
        with_pending(Some(pending(9, 7)), || {
            with_pending(Some(pending(10, 8)), || {
                assert_eq!(take_pending(), Some(pending(10, 8)));
                assert_eq!(take_pending(), None);
            });

            with_pending(None, || {
                assert_eq!(take_pending(), None);
            });

            assert_eq!(take_pending(), Some(pending(9, 7)));
            assert_eq!(take_pending(), None);
        });

        assert_eq!(take_pending(), None);
    }

    #[test]
    fn pending_pill_state_restores_across_an_unwind() {
        with_pending(Some(pending(9, 7)), || {
            let unwound = catch_unwind(AssertUnwindSafe(|| {
                with_pending(Some(pending(10, 8)), || {
                    std::panic::resume_unwind(Box::new(()));
                });
            }));

            assert!(unwound.is_err());
            assert_eq!(take_pending(), Some(pending(9, 7)));
        });

        assert_eq!(take_pending(), None);
    }
}
