use std::{
    collections::{HashMap, HashSet},
    ffi::c_void,
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{
        OnceLock,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use iced_x86::{Instruction, Mnemonic, OpKind, Register};
use parking_lot::Mutex;
use serde_json::Value;
use tracing::warn;
use vibecord_control::{Client, ClientError};

use super::{
    main_thread::{self, Job},
    platform_badges::{avatar_builder, centre_setter},
    platform_icons::{decode, function, gpr, read_usize, synced_before},
    profile_popout::{self, Place},
    settings_view::{self, ViewKit},
    silent_typing_button::{ClickVtable, ElementButton, element_button},
    text_field::slot_call,
};
use crate::{
    hook::{HookError, InlineHook},
    image::{Located, MainImage},
    registry::Hook,
    scan::Pattern,
};

const PLUGIN: &str = "who-reacted";
const QUESTION: &str = "reactors";
const THUNK: &str =
    "50 48 8b 47 ? 44 0f b6 80 ? ? ? ? 48 89 0c 24 6a 04 59 6a 01 41 59 ff 15 ? ? ? ? 59 c3";
const ID_FORMAT: &[u8] = b"reaction-{}-{}reaction-skin-";
const AVATAR_TYPE: &[u8] = b"mana_gpui::components::avatar::Avatar";
const AVATAR_ANY_PROLOGUE: &str = "53 48 81 ec ? ? ? ? 48 89 fb";
const CALLER_BEFORE: usize = 0x100;
const CALLER_AFTER: usize = 0x100;
const FORMAT_AFTER: usize = 0x30;
const ID_COPY_BEFORE: usize = 0x1800;
const EPILOGUE_AFTER: usize = 0x3000;
const AVATAR_ANY_BEFORE: usize = 0x80;
const ARGUMENT_SETUP: usize = 3;
const SCRATCH_BYTES: usize = 0x1000;
const SMALLEST_AVATAR: usize = 0;
const AVATAR_GAP_REMS: f32 = 0.25;
const FRESH_FOR: Duration = Duration::from_millis(100);
const FAILED_PAUSE: Duration = Duration::from_secs(1);
const CONTROL_TIMEOUT: Duration = Duration::from_millis(50);
const ASK_AT_MOST: usize = 100;
const NAMES_KEPT: usize = 10_000;
const WATCH_EVERY: Duration = Duration::from_millis(500);
const WAIT_AT_MOST: Duration = Duration::from_secs(10);
const WATCH_THREAD: &str = "vibecord-reactors";
const DISCORD_EPOCH_MILLIS: u64 = 1_420_070_400_000;
const TIMESTAMP_SHIFT: u32 = 22;
const DAY_MILLIS: u64 = 86_400_000;
const WORD: i64 = size_of::<usize>() as i64;
const NO_GUILD: usize = 0;
const NO_FLAG: usize = 0;
const SET_FLAG: usize = 1;
const SHARED_FOREVER: usize = 1 << 40;
const BUTTON_LABEL_KEY: &str = "VIBECORD_REACTOR_OPEN_PROFILE";
const BUTTON_LABEL_TEXT: &str = "Open profile";
const AVATAR_PIXELS: f32 = 16.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CallerSite {
    pub context_at: usize,
    pub app: Register,
    pub convert: usize,
    pub convert_slot: usize,
}

#[derive(Clone, Copy, Debug)]
struct Kit {
    call: usize,
    entry: usize,
    original: usize,
    message_at: usize,
    bar_vtable: usize,
    avatar: usize,
    avatar_any: usize,
    view: ViewKit,
    centre: Option<usize>,
    popout: bool,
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Reactor {
    id: u64,
    name: &'static str,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Answered {
    reactors: Vec<(u64, String)>,
    channel: Option<u64>,
    guild: Option<u64>,
}

#[derive(Default)]
struct Known {
    reactors: HashMap<u64, Vec<Reactor>>,
    places: HashMap<u64, Place>,
    waiting: HashMap<u64, Instant>,
    wanted: Vec<u64>,
    asked: Option<Instant>,
    failed: bool,
}

impl Known {
    fn due(&self) -> bool {
        let pause = if self.failed { FAILED_PAUSE } else { FRESH_FOR };

        self.asked.is_none_or(|asked| asked.elapsed() >= pause)
    }

    fn want(&mut self, message: u64) {
        if !self.wanted.contains(&message) && self.wanted.len() < ASK_AT_MOST {
            self.wanted.push(message);
        }
    }

    fn drew(&mut self, message: u64, showed_reactors: bool, now: Instant) {
        if showed_reactors {
            self.waiting.remove(&message);
        } else {
            self.waiting.entry(message).or_insert(now);
        }
    }

    fn still_waiting(&mut self, now: Instant) -> Vec<u64> {
        self.waiting
            .retain(|_, since| now.duration_since(*since) < WAIT_AT_MOST);

        let waiting: Vec<u64> = self.waiting.keys().copied().collect();

        for &message in &waiting {
            self.want(message);
        }

        waiting
    }

    fn arrived(&mut self, waited_for: &[u64]) -> bool {
        let arrived: Vec<u64> = waited_for
            .iter()
            .copied()
            .filter(|message| {
                self.reactors
                    .get(message)
                    .is_some_and(|reactors| !reactors.is_empty())
            })
            .collect();

        for message in &arrived {
            self.waiting.remove(message);
        }

        !arrived.is_empty()
    }
}

type ConvertFn = extern "C-unwind" fn(*mut u8, *mut u8, *const usize) -> *mut u8;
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

static KIT: OnceLock<Option<Kit>> = OnceLock::new();
static ORIGINAL: AtomicUsize = AtomicUsize::new(0);
static KNOWN: Mutex<Option<Known>> = Mutex::new(None);
static CLIENT: Mutex<Option<Client>> = Mutex::new(None);
static NAMES: Mutex<Option<HashSet<&'static str>>> = Mutex::new(None);
static REACTOR_IDS: Mutex<Option<HashMap<u64, &'static str>>> = Mutex::new(None);
static REACTOR_DATA: Mutex<Option<HashMap<(u64, u64), &'static ClickData>>> = Mutex::new(None);
static WATCHING: AtomicBool = AtomicBool::new(false);
static REACTOR_CLICK: ClickVtable = ClickVtable::new(reactor_clicked);

fn reactor_id(user: u64) -> &'static str {
    REACTOR_IDS
        .lock()
        .get_or_insert_with(HashMap::new)
        .entry(user)
        .or_insert_with(|| Box::leak(format!("vibecord-reactor-{user}").into_boxed_str()))
}

type ClickData = [usize; 4];

fn reactor_data(user: u64, message: u64) -> &'static ClickData {
    REACTOR_DATA
        .lock()
        .get_or_insert_with(HashMap::new)
        .entry((user, message))
        .or_insert_with(|| {
            Box::leak(Box::new([
                SHARED_FOREVER,
                SHARED_FOREVER,
                user as usize,
                message as usize,
            ]))
        })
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
            data: reactor_data(user, message).as_ptr(),
            vtable: &REACTOR_CLICK,
        },
    )
}

fn writes(instruction: &Instruction, register: Register) -> bool {
    instruction.op_count() > 0
        && instruction.op0_kind() == OpKind::Register
        && gpr(instruction.op0_register()).is_some_and(|index| Some(index) == gpr(register))
        && !matches!(
            instruction.mnemonic(),
            Mnemonic::Cmp | Mnemonic::Test | Mnemonic::Push
        )
}

fn rsp_rise(instruction: &Instruction) -> i64 {
    let adjusts_rsp = instruction.op_count() == 2
        && instruction.op0_kind() == OpKind::Register
        && instruction.op0_register() == Register::RSP;

    match instruction.mnemonic() {
        Mnemonic::Push => -WORD,
        Mnemonic::Pop => WORD,
        Mnemonic::Add | Mnemonic::Sub if adjusts_rsp => i64::MIN,
        _ => 0,
    }
}

fn is_register_move(instruction: &Instruction, to: Register, from: Register) -> bool {
    instruction.mnemonic() == Mnemonic::Mov
        && instruction.op_count() == 2
        && instruction.op0_kind() == OpKind::Register
        && instruction.op0_register() == to
        && instruction.op1_kind() == OpKind::Register
        && instruction.op1_register() == from
}

fn stack_operand(instruction: &Instruction, operand: u32) -> Option<usize> {
    let on_stack = instruction.op_kind(operand) == OpKind::Memory
        && instruction.memory_base() == Register::RSP
        && instruction.memory_index() == Register::None;

    on_stack
        .then(|| usize::try_from(instruction.memory_displacement64()).ok())
        .flatten()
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

pub fn caller_site(before: &[Instruction], after: &[Instruction]) -> Option<CallerSite> {
    let context_at = before.iter().rev().find_map(|instruction| {
        let loads_rdi =
            instruction.mnemonic() == Mnemonic::Lea && instruction.op0_register() == Register::RDI;

        loads_rdi.then(|| stack_operand(instruction, 1)).flatten()
    })?;
    let app = before.iter().rev().find_map(|instruction| {
        let moves_rcx = instruction.mnemonic() == Mnemonic::Mov
            && instruction.op0_kind() == OpKind::Register
            && instruction.op0_register() == Register::RCX
            && instruction.op1_kind() == OpKind::Register;

        moves_rcx.then(|| instruction.op1_register())
    })?;

    if !is_callee_saved(app) {
        return None;
    }

    let [_, test, branch, ..] = after else {
        return None;
    };
    let tests_rax = test.mnemonic() == Mnemonic::Test
        && test.op0_register() == Register::RAX
        && test.op1_register() == Register::RAX;

    if !tests_rax || branch.mnemonic() != Mnemonic::Je {
        return None;
    }

    let empty = usize::try_from(branch.near_branch_target()).ok()?;
    let present: Vec<&Instruction> = after[3..]
        .iter()
        .take_while(|instruction| (instruction.ip() as usize) < empty)
        .collect();

    let at = present
        .iter()
        .rposition(|instruction| slot_call(instruction).is_some())?;
    let convert = present[at];
    let leading = &present[at.saturating_sub(ARGUMENT_SETUP)..at];

    let passes_the_box = leading
        .iter()
        .any(|instruction| is_register_move(instruction, Register::RSI, Register::RAX));
    let keeps_app = !present[..at]
        .iter()
        .any(|instruction| writes(instruction, app));
    let rise: i64 = present[..at]
        .iter()
        .map(|instruction| rsp_rise(instruction))
        .try_fold(0i64, |total, rise| {
            (rise != i64::MIN).then_some(total + rise)
        })?;

    if !passes_the_box || !keeps_app || rise != 0 {
        return None;
    }

    Some(CallerSite {
        context_at,
        app,
        convert: convert.ip() as usize,
        convert_slot: slot_call(convert)?,
    })
}

fn loaded_from(previous: &Instruction, register: Register) -> Option<(Register, usize)> {
    let loads = previous.mnemonic() == Mnemonic::Mov
        && previous.op0_kind() == OpKind::Register
        && previous.op0_register() == register
        && previous.op1_kind() == OpKind::Memory
        && previous.memory_index() == Register::None;

    loads
        .then(|| {
            usize::try_from(previous.memory_displacement64())
                .ok()
                .map(|displacement| (previous.memory_base(), displacement))
        })
        .flatten()
}

fn stored_to(instruction: &Instruction) -> Option<(usize, Register)> {
    let stores = instruction.mnemonic() == Mnemonic::Mov
        && instruction.op1_kind() == OpKind::Register
        && instruction.op1_register().is_gpr64();

    stores
        .then(|| stack_operand(instruction, 0).map(|slot| (slot, instruction.op1_register())))
        .flatten()
}

pub fn message_offset(before: &[Instruction], format: &[Instruction]) -> Option<usize> {
    let argument = format
        .iter()
        .skip(1)
        .take_while(|instruction| instruction.mnemonic() != Mnemonic::Call)
        .find_map(|instruction| {
            let loads_rcx = instruction.mnemonic() == Mnemonic::Lea
                && instruction.op0_register() == Register::RCX;

            loads_rcx.then(|| stack_operand(instruction, 1)).flatten()
        })?;

    let copied_from = before.windows(2).rev().find_map(|pair| {
        let (slot, register) = stored_to(&pair[1])?;

        if slot != argument {
            return None;
        }

        match loaded_from(&pair[0], register)? {
            (Register::RSP, source) => Some(Some(source)),
            _ => Some(None),
        }
    })??;

    let mut fields = before.windows(2).filter_map(|pair| {
        let (slot, register) = stored_to(&pair[1])?;
        let (base, field) = loaded_from(&pair[0], register)?;

        (slot == copied_from && base != Register::RSP).then_some(field)
    });

    let field = fields.next()?;

    fields.next().is_none().then_some(field)
}

pub fn bar_vtable(after: &[Instruction]) -> Option<usize> {
    let mut found = after.windows(3).filter_map(|run| {
        let loads_rdx = run[0].mnemonic() == Mnemonic::Lea
            && run[0].op0_register() == Register::RDX
            && run[0].is_ip_rel_memory_operand();
        let returns_box = is_register_move(&run[1], Register::RAX, Register::RBX);
        let unwinds = run[2].mnemonic() == Mnemonic::Add
            && run[2].op0_kind() == OpKind::Register
            && run[2].op0_register() == Register::RSP;

        (loads_rdx && returns_box && unwinds).then(|| run[0].ip_rel_memory_address() as usize)
    });

    let vtable = found.next()?;

    found.next().is_none().then_some(vtable)
}

fn only<T: Copy>(found: &[T]) -> Option<T> {
    match found {
        [one] => Some(*one),
        _ => None,
    }
}

fn thunk_call(image: &MainImage) -> Option<usize> {
    let pattern: Pattern = THUNK.parse().ok()?;
    let thunk = only(&image.find_all(&pattern))?;
    let slots = image.words_within(thunk..thunk + 1);

    only(&image.call_references(&slots))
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

    only(&found)
}

fn entry_for(register: Register) -> Option<usize> {
    let entry: extern "C" fn() = match register {
        Register::RBX => rbx_entry,
        Register::RBP => rbp_entry,
        Register::R12 => r12_entry,
        Register::R13 => r13_entry,
        Register::R14 => r14_entry,
        Register::R15 => r15_entry,
        _ => return None,
    };

    Some(entry as usize)
}

fn resolve(image: &MainImage) -> Option<Kit> {
    let view = settings_view::kit()?;
    let call = thunk_call(image)?;

    let before = synced_before(image, call, CALLER_BEFORE)?;
    let after = decode(image.code(call, CALLER_AFTER)?, call);

    let site = caller_site(&before, &after)?;

    let format = only(&image.lea_references(&image.find_data(ID_FORMAT)))?;
    let format_after = decode(image.code(format, FORMAT_AFTER)?, format);
    let format_before = synced_before(image, format, ID_COPY_BEFORE)?;

    let field = message_offset(&format_before, &format_after)?;
    let render_rest = decode(image.code(format, EPILOGUE_AFTER)?, format);

    let original = read_usize(image, site.convert_slot).filter(|target| image.is_code(*target))?;

    Some(Kit {
        call: site.convert,
        entry: entry_for(site.app)?,
        original,
        message_at: site.context_at + field,
        bar_vtable: bar_vtable(&render_rest)?,
        avatar: avatar_builder(image)?,
        avatar_any: avatar_any(image)?,
        view,
        popout: profile_popout::prepare(image),
        centre: centre_setter(image),
    })
}

fn resolved(image: &MainImage) -> Option<Kit> {
    *KIT.get_or_init(|| resolve(image))
}

fn kit() -> Option<&'static Kit> {
    KIT.get()?.as_ref()
}

fn is_plausible_message(id: u64) -> bool {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_millis() as u64);
    let latest = now.saturating_sub(DISCORD_EPOCH_MILLIS) + DAY_MILLIS;

    let minted = id >> TIMESTAMP_SHIFT;

    minted > 0 && minted < latest
}

fn interned(name: &str) -> &'static str {
    let mut names = NAMES.lock();

    let names = names.get_or_insert_with(HashSet::new);

    if let Some(known) = names.get(name) {
        return known;
    }

    if names.len() >= NAMES_KEPT {
        return "";
    }

    let leaked: &'static str = Box::leak(name.to_owned().into_boxed_str());

    names.insert(leaked);

    leaked
}

fn snowflake(value: Option<&Value>) -> Option<u64> {
    value?.as_str()?.parse().ok()
}

pub fn parse_answer(answer: &Value) -> HashMap<u64, Answered> {
    answer
        .get("messages")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|entry| {
            let message = entry.get(0)?.as_str()?.parse().ok()?;
            let reactors = entry
                .get(1)?
                .as_array()?
                .iter()
                .filter_map(|reactor| {
                    Some((
                        reactor.get(0)?.as_str()?.parse().ok()?,
                        reactor.get(1)?.as_str()?.to_owned(),
                    ))
                })
                .collect();

            Some((
                message,
                Answered {
                    reactors,
                    channel: snowflake(entry.get(2)),
                    guild: snowflake(entry.get(3)),
                },
            ))
        })
        .collect()
}

fn question(asked: &[u64]) -> String {
    let mut question = QUESTION.to_owned();

    for id in asked {
        question.push(' ');
        question.push_str(&id.to_string());
    }

    question
}

fn ask(client: &mut Option<Client>, question: &str) -> Result<Value, ClientError> {
    let connected = match client.take() {
        Some(connected) => connected,
        None => Client::from_env(CONTROL_TIMEOUT)?,
    };
    let connected = client.insert(connected);

    let answer = connected.query(PLUGIN, question);

    if answer.is_err() {
        *client = None;
    }

    answer
}

fn apply(known: &mut Known, asked: &[u64], answer: &Value) {
    let answered = parse_answer(answer);

    if answer.is_null() {
        known.reactors.clear();
        known.places.clear();
    }

    for id in asked {
        match answered.get(id) {
            Some(answer) => {
                let reactors = answer
                    .reactors
                    .iter()
                    .map(|(user, name)| Reactor {
                        id: *user,
                        name: interned(name),
                    })
                    .collect();

                known.reactors.insert(*id, reactors);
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
}

fn refresh(client: &mut Option<Client>) {
    let asked = {
        let mut known = KNOWN.lock();

        let known = known.get_or_insert_with(Known::default);

        if !known.due() {
            return;
        }

        known.asked = Some(Instant::now());
        std::mem::take(&mut known.wanted)
    };

    if asked.is_empty() {
        return;
    }

    let answer = ask(client, &question(&asked));

    let mut known = KNOWN.lock();

    let known = known.get_or_insert_with(Known::default);

    match &answer {
        Ok(answer) => apply(known, &asked, answer),
        Err(error) => {
            if !known.failed {
                warn!(%error, "asking Who Reacted for a message's reactors failed");
            }
        }
    }

    known.failed = answer.is_err();
}

fn reactors_of(message: u64) -> Vec<Reactor> {
    {
        let mut known = KNOWN.lock();

        known.get_or_insert_with(Known::default).want(message);
    }

    if let Some(mut client) = CLIENT.try_lock() {
        refresh(&mut client);
    }

    KNOWN
        .lock()
        .as_ref()
        .and_then(|known| known.reactors.get(&message).cloned())
        .unwrap_or_default()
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

    if kit.popout && clickable(element.at(), reactor.id, message, button.at()) {
        return button;
    }

    element
}

fn avatars_for(
    kit: &Kit,
    vtable: *const usize,
    app: *mut c_void,
    frame: *const u8,
) -> Vec<Box<Scratch>> {
    if vtable as usize != kit.bar_vtable {
        return Vec::new();
    }

    let message = unsafe { frame.add(kit.message_at).cast::<u64>().read_unaligned() };

    if !is_plausible_message(message) {
        return Vec::new();
    }

    let reactors = reactors_of(message);

    KNOWN.lock().get_or_insert_with(Known::default).drew(
        message,
        !reactors.is_empty(),
        Instant::now(),
    );

    reactors
        .into_iter()
        .map(|reactor| avatar_element(kit, reactor, message, app))
        .collect()
}

fn watch_waiting() {
    loop {
        thread::sleep(WATCH_EVERY);

        if !main_thread::available() {
            continue;
        }

        let waited_for = KNOWN
            .lock()
            .get_or_insert_with(Known::default)
            .still_waiting(Instant::now());

        if waited_for.is_empty() {
            continue;
        }

        refresh(&mut CLIENT.lock());

        let arrived = KNOWN
            .lock()
            .as_mut()
            .is_some_and(|known| known.arrived(&waited_for));

        if arrived {
            main_thread::run_on_main_thread(Job::RefreshMainWindow);
        }
    }
}

fn watch_waiting_in_background() {
    if WATCHING.swap(true, Ordering::AcqRel) {
        return;
    }

    let spawned = thread::Builder::new()
        .name(WATCH_THREAD.into())
        .spawn(watch_waiting);

    if let Err(error) = spawned {
        warn!(%error, "starting the reactor avatar watch failed");
        WATCHING.store(false, Ordering::Release);
    }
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

fn avatar_cell(kit: &Kit, avatar: *mut u8, out: *mut u8) {
    let picks = kit.view.picks;

    let mut first = Scratch::new();
    let mut second = Scratch::new();

    row(kit, &mut first, &mut second);

    if let Some(flex) = kit.view.flex {
        function::<RestyleFn>(flex.gutter)(second.at(), first.at());
        std::mem::swap(&mut first, &mut second);
        flex.padding
            .write_rems(first.at(), [0.0, 0.0, 0.0, AVATAR_GAP_REMS]);
    }

    function::<ChildFn>(picks.child)(second.at(), first.at(), avatar);
    function::<RestyleFn>(kit.view.into_any)(out, second.at());
}

fn assemble(kit: &Kit, bar: *mut u8, mut avatars: Vec<Box<Scratch>>, out: *mut u8) {
    let picks = kit.view.picks;

    let mut current = Scratch::new();
    let mut spare = Scratch::new();

    row(kit, &mut current, &mut spare);
    function::<ChildFn>(picks.child)(spare.at(), current.at(), bar);
    std::mem::swap(&mut current, &mut spare);

    for avatar in &mut avatars {
        let mut cell = Scratch::new();

        avatar_cell(kit, avatar.at(), cell.at());
        function::<ChildFn>(picks.child)(spare.at(), current.at(), cell.at());
        std::mem::swap(&mut current, &mut spare);
    }

    function::<RestyleFn>(kit.view.into_any)(out, current.at());
}

extern "C-unwind" fn convert_detour(
    out: *mut u8,
    data: *mut u8,
    vtable: *const usize,
    app: *mut c_void,
    frame: *const u8,
) -> *mut u8 {
    let original = function::<ConvertFn>(ORIGINAL.load(Ordering::Acquire));

    let Some(kit) = kit() else {
        return original(out, data, vtable);
    };

    let avatars =
        catch_unwind(AssertUnwindSafe(|| avatars_for(kit, vtable, app, frame))).unwrap_or_default();

    if avatars.is_empty() {
        return original(out, data, vtable);
    }

    let mut bar = Scratch::new();

    original(bar.at(), data, vtable);

    let _ = catch_unwind(AssertUnwindSafe(|| assemble(kit, bar.at(), avatars, out)));

    out
}

macro_rules! app_entry {
    ($name:ident, $register:literal) => {
        #[unsafe(naked)]
        extern "C" fn $name() {
            std::arch::naked_asm!(
                concat!("mov rcx, ", $register),
                "lea r8, [rsp + 8]",
                "jmp {detour}",
                detour = sym convert_detour,
            )
        }
    };
}

app_entry!(rbx_entry, "rbx");
app_entry!(rbp_entry, "rbp");
app_entry!(r12_entry, "r12");
app_entry!(r13_entry, "r13");
app_entry!(r14_entry, "r14");
app_entry!(r15_entry, "r15");

pub struct ReactionAvatars;

impl Hook for ReactionAvatars {
    fn id(&self) -> &'static str {
        "reaction-avatars"
    }

    fn summary(&self) -> &'static str {
        "draws the avatars of the first people who reacted after a message's reactions (Who \
         Reacted)"
    }

    fn locate(&self, image: &MainImage) -> Located {
        resolved(image).map_or(Located::NotFound, |kit| Located::At(kit.call))
    }

    unsafe fn install(&self, target: *mut u8) -> Result<InlineHook, HookError> {
        let Some(kit) = kit() else {
            return Err(HookError::Unresolved { ip: target as u64 });
        };

        ORIGINAL.store(kit.original, Ordering::Release);

        let hook = unsafe { InlineHook::redirect_call(target, kit.entry as *const u8) }?;

        watch_waiting_in_background();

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

    const CALLER_AT: usize = 0x0f74_0e76;
    const CALLER: &str = "48 89 44 24 30 49 8b b6 20 01 00 00 48 83 c6 10 48 83 c0 10 48 8d 7c 24 68 \
         48 89 c2 4c 89 f9 ff 15 ed a4 32 09 48 85 c0 74 53 f3 41 0f 10 86 28 01 00 00 f3 41 0f 10 \
         8e 2c 01 00 00 48 89 c7 48 89 d6 ff 15 d2 a4 32 09 41 0f b6 8e 30 01 00 00 48 89 c7 48 89 \
         d6 89 ca ff 15 c4 a4 32 09 6a 01 59 48 89 c7 48 89 d6 89 ca ff 15 bb a4 32 09 48 89 df 48 \
         89 c6 ff 15 07 7d 32 09 eb 09 48 89 df ff 15 6c 8e 1b 09";
    const THUNK_CALL: usize = 0x0f74_0e95;

    fn caller() -> (Vec<Instruction>, Vec<Instruction>) {
        let all = decode(&bytes(CALLER), CALLER_AT);
        let at = all
            .iter()
            .position(|instruction| instruction.ip() as usize == THUNK_CALL)
            .unwrap();

        (all[..at].to_vec(), all[at..].to_vec())
    }

    #[test]
    fn the_bar_is_converted_where_the_accessory_hands_on_its_box() {
        let (before, after) = caller();

        assert_eq!(
            caller_site(&before, &after),
            Some(CallerSite {
                context_at: 0x68,
                app: Register::R15,
                convert: 0x0f74_0eeb,
                convert_slot: 0x18a6_8bf8,
            })
        );
    }

    #[test]
    fn an_app_register_overwritten_before_the_conversion_is_refused() {
        let mut code = bytes(CALLER);
        let convert_setup = 0x0f74_0ee5 - CALLER_AT;

        code.splice(convert_setup..convert_setup, bytes("4d 31 ff"));

        let all = decode(&code, CALLER_AT);
        let at = all
            .iter()
            .position(|instruction| instruction.ip() as usize == THUNK_CALL)
            .unwrap();

        assert_eq!(caller_site(&all[..at], &all[at..]), None);
    }

    #[test]
    fn the_message_id_is_the_field_the_pill_ids_are_formatted_from() {
        let before = decode(
            &bytes(
                "48 8b 82 c8 00 00 00 48 89 44 24 30 8b 42 30 89 84 24 38 05 00 00 48 8b 44 24 30 \
                 48 89 84 24 a0 05 00 00",
            ),
            0x0cf1_ccfe,
        );
        let format = decode(
            &bytes(
                "48 8d 35 54 c3 b9 f4 6a 0e 5a 48 8d 8c 24 a0 05 00 00 4c 8d 84 24 d0 01 00 00 e8 \
                 29 64 ec ff",
            ),
            0x0cf1_dc17,
        );

        assert_eq!(message_offset(&before, &format), Some(0xc8));
    }

    #[test]
    fn the_bar_vtable_is_the_one_the_render_returns_with_its_box() {
        let after = decode(
            &bytes("48 8d 15 ea 32 19 0b 48 89 d8 48 81 c4 e8 0d 00 00 5b 41 5c"),
            0x0cf2_03af,
        );

        assert_eq!(bar_vtable(&after), Some(0x180b_36a0));
    }

    #[test]
    fn an_answer_lists_each_message_s_reactors() {
        let answer = json!({ "messages": [
            ["9", [["7", "Alice"], ["8", ""]], "50", "70"],
            ["10", [], "51", null],
            ["11", []]
        ] });

        let parsed = parse_answer(&answer);

        assert_eq!(
            parsed[&9],
            Answered {
                reactors: vec![(7, "Alice".to_owned()), (8, String::new())],
                channel: Some(50),
                guild: Some(70),
            }
        );
        assert_eq!(
            parsed[&10],
            Answered {
                reactors: Vec::new(),
                channel: Some(51),
                guild: None,
            }
        );
        assert_eq!(parsed[&11], Answered::default());
        assert!(parse_answer(&Value::Null).is_empty());
    }

    #[test]
    fn a_message_drawn_without_reactors_is_asked_about_until_they_arrive() {
        let start = Instant::now();
        let mut known = Known::default();

        known.drew(9, false, start);
        known.drew(10, true, start);

        assert_eq!(known.still_waiting(start), vec![9]);
        assert_eq!(known.wanted, vec![9]);
        assert!(!known.arrived(&[9]));

        known.reactors.insert(
            9,
            vec![Reactor {
                id: 7,
                name: "Alice",
            }],
        );

        assert!(known.arrived(&[9]));
        assert!(known.still_waiting(start).is_empty());
    }

    #[test]
    fn a_message_whose_reactors_never_come_is_given_up() {
        let start = Instant::now();
        let mut known = Known::default();

        known.drew(9, false, start);
        known.drew(9, false, start + WAIT_AT_MOST / 2);

        assert_eq!(known.still_waiting(start + WAIT_AT_MOST / 2), vec![9]);
        assert!(known.still_waiting(start + WAIT_AT_MOST).is_empty());
    }

    #[test]
    fn only_real_message_ids_are_read() {
        assert!(is_plausible_message(1_581_748_798_986_649_895));
        assert!(!is_plausible_message(0x7));
        assert!(!is_plausible_message(u64::MAX));
    }
}
