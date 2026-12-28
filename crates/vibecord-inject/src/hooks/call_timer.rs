use std::{
    cell::{Cell, RefCell},
    ffi::c_void,
    panic::catch_unwind,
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
use vibecord_control::{Client, known::call_timer};

use super::{
    asm::{decode, gpr},
    frames::{self, FrameCallback, called_through_slot},
    kits::{KitId, Kits},
    plugin_switches,
};
use crate::{
    hook::{HookError, InlineHook},
    image::{Located, MainImage},
    registry::{Found, Hook, Need},
    scan::Pattern,
};

const VOICE_CONNECTED: &[u8] = b"CONNECTION_STATUS_VOICE_CONNECTED";
const VIDEO_CONNECTED: &[u8] = b"CONNECTION_STATUS_VIDEO_CONNECTED";
const STATUS_LOOKUP: &str = "48 8d 0d ? ? ? ? 4c 8b 3c c1 48 89 d7 ff 15 ? ? ? ? 49 89 c4 48 89 \
     04 24 4c 89 ff 4c 89 f6 ff 15 ? ? ? ? 49 89 d0 49 83 c4 10 4c 89 e7 4c 89 fe 4c 89 f2 48 89 \
     c1 ff 15";
const LOOKUP_CALL_AT: usize = 0x3a;
const MOST_STATUSES: usize = 16;
const WORD: usize = size_of::<usize>();
const MILLIS_PER_SECOND: i64 = 1000;
const FRESH_FOR: Duration = Duration::from_secs(1);
const CONTROL_TIMEOUT: Duration = Duration::from_millis(250);
const REFRESH_THREAD: &str = "vibecord-call-timer";
const SEPARATOR: &str = " · ";
const ROW_PARTS: [&[u8]; 2] = [b"rtc-ping-chip", b"rtc-popout-anchor"];
const ROW_DECODE: usize = 0x200;
const STATUS_ARG: usize = 0;
const WINDOW_ARG: usize = 3;
const APP_ARG: usize = 4;
const STATUS_TAG_AT: u64 = 0x20;
const TAG_COMPARED_WITHIN: usize = 3;
const VOLATILE: [Register; 9] = [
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
const APP_REGISTERS: [Register; 4] = [Register::RDX, Register::RCX, Register::R8, Register::R9];
const RECOMPUTE_STATUS: u8 = 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StatusLookup {
    call: usize,
    lookup: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Call {
    started_at: i64,
    seconds: bool,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
struct Text {
    ptr: *const u8,
    len: usize,
}

type LookupFn = extern "C-unwind" fn(*const c_void, *const u8, usize, u64, u64) -> Text;
type StatusRow = extern "C-unwind" fn(
    *mut c_void,
    *const c_void,
    *const c_void,
    *const c_void,
    u32,
    u32,
    *const RowStatus,
    *const u8,
    usize,
    *mut c_void,
    *mut c_void,
) -> *mut c_void;

#[repr(C, align(16))]
struct RowStatus {
    cached: [u8; 32],
    tag: u8,
}

static FRESH_STATUS: RowStatus = RowStatus {
    cached: [0; 32],
    tag: RECOMPUTE_STATUS,
};

struct Known {
    call: Option<Call>,
    fetched: Instant,
}

static STATUS: OnceLock<StatusLookup> = OnceLock::new();
static KNOWN: Mutex<Option<Known>> = Mutex::new(None);
static REFRESHING: AtomicBool = AtomicBool::new(false);
static ROW_ORIGINAL: AtomicUsize = AtomicUsize::new(0);
static CALLBACK: FrameCallback<Tick> = FrameCallback::new(redraw_tick);

thread_local! {
    static LABEL: RefCell<String> = const { RefCell::new(String::new()) };
    static ROW_TIME: Cell<Option<(Call, i64)>> = const { Cell::new(None) };
}

fn table_entries(image: &MainImage, key: &[u8]) -> Vec<usize> {
    image
        .find_data(key)
        .into_iter()
        .flat_map(|text| image.words_within(text..text + 1))
        .collect()
}

pub fn resolve(image: &MainImage) -> Option<StatusLookup> {
    let shape = STATUS_LOOKUP.parse::<Pattern>().ok()?;

    let bases: Vec<usize> = table_entries(image, VOICE_CONNECTED)
        .into_iter()
        .flat_map(|entry| {
            (0..MOST_STATUSES).filter_map(move |index| entry.checked_sub(index * WORD))
        })
        .collect();

    let mut calls: Vec<usize> = image
        .lea_references(&bases)
        .into_iter()
        .filter(|&site| {
            image
                .code(site, shape.len())
                .is_some_and(|code| shape.find_all(code) == [0])
        })
        .map(|site| site + LOOKUP_CALL_AT)
        .collect();

    calls.sort_unstable();
    calls.dedup();

    let [call] = calls[..] else {
        return None;
    };

    Some(StatusLookup {
        call,
        lookup: called_through_slot(image, call)?,
    })
}

pub fn elapsed_label(elapsed: Duration, seconds: bool) -> String {
    let total = elapsed.as_secs();
    let (hours, minutes, secs) = (total / 3600, total / 60 % 60, total % 60);

    match (seconds, hours) {
        (true, 0) => format!("{minutes}:{secs:02}"),
        (true, _) => format!("{hours}:{minutes:02}:{secs:02}"),
        (false, 0) => format!("{minutes} min"),
        (false, _) => format!("{hours} h {minutes:02} min"),
    }
}

pub fn timed_label(status: &str, call: Call, now_millis: i64) -> String {
    format!(
        "{status}{SEPARATOR}{}",
        elapsed_label(call.elapsed(now_millis), call.seconds)
    )
}

impl Call {
    fn elapsed(self, now: i64) -> Duration {
        Duration::from_millis(now.saturating_sub(self.started_at).max(0) as u64)
    }

    fn display_tick(self, now: i64) -> u64 {
        self.elapsed(now).as_secs() / if self.seconds { 1 } else { 60 }
    }
}

pub fn read_call(answer: &Value) -> Option<Call> {
    Some(Call {
        started_at: answer.get("started_at")?.as_i64()?,
        seconds: answer
            .get("seconds")
            .and_then(Value::as_bool)
            .unwrap_or(true),
    })
}

fn refresh() {
    let call = match Client::from_env(CONTROL_TIMEOUT)
        .and_then(|mut client| client.query(call_timer::ID, call_timer::CALL))
    {
        Ok(answer) => read_call(&answer),

        Err(error) => {
            warn!(%error, "asking the call timer when the call started failed");
            KNOWN.lock().as_ref().and_then(|known| known.call)
        }
    };

    *KNOWN.lock() = Some(Known {
        call,
        fetched: Instant::now(),
    });
}

fn refresh_in_background() {
    if REFRESHING.swap(true, Ordering::AcqRel) {
        return;
    }

    let spawned = thread::Builder::new()
        .name(REFRESH_THREAD.into())
        .spawn(|| {
            refresh();
            REFRESHING.store(false, Ordering::Release);
        });

    if let Err(error) = spawned {
        warn!(%error, "starting the call timer refresh failed");
        REFRESHING.store(false, Ordering::Release);
    }
}

fn current_call() -> Option<Call> {
    call_snapshot().0
}

fn call_snapshot() -> (Option<Call>, bool) {
    let known = KNOWN.lock();

    if known
        .as_ref()
        .is_none_or(|known| known.fetched.elapsed() >= FRESH_FOR)
    {
        refresh_in_background();
    }

    (
        known.as_ref().and_then(|known| known.call),
        REFRESHING.load(Ordering::Acquire),
    )
}

fn now_millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_millis() as i64)
}

fn is_connected_key(key: *const u8, len: usize) -> bool {
    if key.is_null() || len != VOICE_CONNECTED.len() {
        return false;
    }

    let key = unsafe { std::slice::from_raw_parts(key, len) };

    key == VOICE_CONNECTED || key == VIDEO_CONNECTED
}

fn substitute(key: *const u8, key_len: usize, text: Text) -> Option<Text> {
    if text.ptr.is_null() || !is_connected_key(key, key_len) {
        return None;
    }

    let (call, now) = if ROW_ORIGINAL.load(Ordering::Acquire) == 0 {
        (current_call()?, now_millis())
    } else {
        ROW_TIME.get()?
    };

    let status = unsafe { std::slice::from_raw_parts(text.ptr, text.len) };
    let status = std::str::from_utf8(status).ok()?;

    let label = timed_label(status, call, now);

    LABEL.with_borrow_mut(|kept| {
        *kept = label;

        Some(Text {
            ptr: kept.as_ptr(),
            len: kept.len(),
        })
    })
}

extern "C-unwind" fn lookup_detour(
    catalog: *const c_void,
    key: *const u8,
    key_len: usize,
    hash_low: u64,
    hash_high: u64,
) -> Text {
    let lookup = STATUS.get().map_or(0, |status| status.lookup);
    let original = unsafe { std::mem::transmute::<usize, LookupFn>(lookup) };

    let text = original(catalog, key, key_len, hash_low, hash_high);

    catch_unwind(|| substitute(key, key_len, text))
        .ok()
        .flatten()
        .unwrap_or(text)
}

pub struct CallTimer;

impl Hook for CallTimer {
    fn id(&self) -> &'static str {
        "call-timer"
    }

    fn summary(&self) -> &'static str {
        "adds how long the call has lasted to Voice Connected in the voice panel (Call Timer)"
    }

    fn locate(&self, image: &MainImage, _kits: &Kits, found: &mut Found) -> Located {
        match resolve(image) {
            Some(status) => {
                let call = status.call;

                found.keep(status);

                Located::At(call)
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
        let Some(&status) = found
            .get::<StatusLookup>()
            .filter(|status| status.lookup != 0)
        else {
            return Err(HookError::Unresolved { ip: target as u64 });
        };

        let _ = STATUS.set(status);

        let installed = unsafe { InlineHook::redirect_call(target, lookup_detour as *const u8) }?;

        refresh_in_background();

        Ok(installed)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tick {
    Timed(Call, u64),
    Awaiting { second: i64 },
    Off,
}

impl Tick {
    fn new(call: Option<Call>, plugin_on: bool, now: i64) -> Self {
        match call {
            Some(call) => Self::Timed(call, call.display_tick(now)),

            None if plugin_on => Self::Awaiting {
                second: now / MILLIS_PER_SECOND,
            },

            None => Self::Off,
        }
    }

    fn pending(self, fetching: bool) -> bool {
        self != Self::Off || fetching
    }
}

struct RowTime(Option<(Call, i64)>);

impl Drop for RowTime {
    fn drop(&mut self) {
        ROW_TIME.set(self.0);
    }
}

extern "C-unwind" fn row_detour(
    out: *mut c_void,
    model: *const c_void,
    voice: *const c_void,
    context: *const c_void,
    flags: u32,
    kind: u32,
    status: *const RowStatus,
    id: *const u8,
    id_len: usize,
    window: *mut c_void,
    app: *mut c_void,
) -> *mut c_void {
    let original =
        unsafe { std::mem::transmute::<usize, StatusRow>(ROW_ORIGINAL.load(Ordering::Acquire)) };
    let (call, fetching) = call_snapshot();
    let now = now_millis();

    let tick = Tick::new(
        call,
        plugin_switches::is_on_without_waiting(call_timer::ID),
        now,
    );

    let status = if call.is_some() {
        &FRESH_STATUS
    } else {
        status
    };
    let rendered = {
        let _previous = RowTime(ROW_TIME.replace(call.map(|call| (call, now))));

        original(
            out, model, voice, context, flags, kind, status, id, id_len, window, app,
        )
    };

    if tick.pending(fetching)
        && let Some(frames) = frames::resolved()
    {
        let _ = catch_unwind(|| unsafe { frames.enqueue(window, &CALLBACK, tick) });
    }

    rendered
}

extern "C-unwind" fn redraw_tick(tick: *const Tick, window: *mut c_void, _app: *mut c_void) {
    let _ = catch_unwind(|| {
        let tick = unsafe { tick.read() };
        let (call, fetching) = call_snapshot();
        let plugin_on = plugin_switches::is_on_without_waiting(call_timer::ID);

        let next = Tick::new(call, plugin_on, now_millis());
        let Some(frames) = frames::resolved() else {
            return;
        };

        if tick != next {
            (frames.refresh)(window);
        } else if next.pending(fetching) {
            unsafe { frames.enqueue(window, &CALLBACK, next) };
        }
    });
}

fn stack_depth(prologue: &[Instruction]) -> Option<(usize, u64)> {
    let mut depth = 0;

    for (at, instruction) in prologue.iter().enumerate() {
        match instruction.mnemonic() {
            Mnemonic::Push if instruction.op0_kind() == OpKind::Register => depth += WORD as u64,

            Mnemonic::Sub
                if instruction.op0_register() == Register::RSP
                    && instruction.op1_kind() == OpKind::Immediate32to64 =>
            {
                depth += instruction.immediate(1);
            }

            Mnemonic::Mov
                if instruction.op0_kind() == OpKind::Memory
                    && instruction.memory_base() == Register::RSP => {}
            _ => return (depth > 0).then_some((at, depth)),
        }
    }

    None
}

fn stack_argument(instruction: &Instruction, depth: u64) -> Option<usize> {
    let loads = instruction.mnemonic() == Mnemonic::Mov
        && instruction.op0_kind() == OpKind::Register
        && instruction.op0_register().is_gpr64()
        && instruction.op1_kind() == OpKind::Memory
        && instruction.memory_base() == Register::RSP
        && instruction.memory_index() == Register::None;
    let past_return = instruction
        .memory_displacement64()
        .checked_sub(depth + WORD as u64)?;

    (loads && past_return % WORD as u64 == 0).then_some((past_return / WORD as u64) as usize)
}

fn written(instruction: &Instruction) -> Vec<Option<usize>> {
    let mut registers = match instruction.mnemonic() {
        Mnemonic::Call => VOLATILE.map(gpr).to_vec(),

        Mnemonic::Movsb | Mnemonic::Movsq | Mnemonic::Stosb | Mnemonic::Stosq => {
            [Register::RCX, Register::RSI, Register::RDI]
                .map(gpr)
                .to_vec()
        }

        _ => Vec::new(),
    };

    let writes_first = instruction.op_count() > 0
        && instruction.op0_kind() == OpKind::Register
        && !matches!(
            instruction.mnemonic(),
            Mnemonic::Push | Mnemonic::Cmp | Mnemonic::Test | Mnemonic::Bt
        );

    if writes_first {
        registers.push(gpr(instruction.op0_register()));
    }

    registers
}

fn moves_stack(instruction: &Instruction) -> bool {
    matches!(
        instruction.mnemonic(),
        Mnemonic::Push | Mnemonic::Pop | Mnemonic::Ret
    ) || instruction.op0_register() == Register::RSP
}

fn reads_status_tag(
    instruction: &Instruction,
    held: &[(Option<usize>, usize)],
) -> Option<Register> {
    let loads = instruction.mnemonic() == Mnemonic::Mov
        && instruction.op0_kind() == OpKind::Register
        && instruction.op0_register().is_gpr8()
        && instruction.op1_kind() == OpKind::Memory
        && instruction.memory_displacement64() == STATUS_TAG_AT
        && held.contains(&(gpr(instruction.memory_base()), STATUS_ARG));

    loads.then(|| instruction.op0_register())
}

fn compares_with_recompute(instructions: &[Instruction], tag: Register) -> bool {
    instructions
        .iter()
        .take(TAG_COMPARED_WITHIN)
        .any(|instruction| {
            instruction.mnemonic() == Mnemonic::Cmp
                && instruction.op0_kind() == OpKind::Register
                && instruction.op0_register() == tag
                && instruction.op1_kind() == OpKind::Immediate8
                && instruction.immediate(1) == u64::from(RECOMPUTE_STATUS)
        })
}

fn passes_window_and_app(held: &[(Option<usize>, usize)]) -> bool {
    held.contains(&(gpr(Register::RSI), WINDOW_ARG))
        && APP_REGISTERS
            .iter()
            .any(|&register| held.contains(&(gpr(register), APP_ARG)))
}

pub fn is_status_row(instructions: &[Instruction]) -> bool {
    let Some((body, depth)) = stack_depth(instructions) else {
        return false;
    };
    let mut held: Vec<(Option<usize>, usize)> = Vec::new();
    let mut status_checked = false;

    for (at, instruction) in instructions.iter().enumerate().skip(body) {
        if moves_stack(instruction) {
            return false;
        }

        if instruction.mnemonic() == Mnemonic::Call
            && status_checked
            && passes_window_and_app(&held)
        {
            return true;
        }

        if let Some(tag) = reads_status_tag(instruction, &held) {
            status_checked |= compares_with_recompute(&instructions[at + 1..], tag);
        }

        let copied = (instruction.mnemonic() == Mnemonic::Mov
            && instruction.op0_kind() == OpKind::Register
            && instruction.op1_kind() == OpKind::Register)
            .then(|| {
                held.iter()
                    .find(|(register, _)| *register == gpr(instruction.op1_register()))
                    .map(|&(_, argument)| argument)
            })
            .flatten();
        let loaded = stack_argument(instruction, depth).or(copied);

        for register in written(instruction) {
            held.retain(|&(holder, _)| holder != register);
        }

        if let Some(argument) = loaded {
            held.push((gpr(instruction.op0_register()), argument));
        }
    }

    false
}

pub struct Redraw;

impl Hook for Redraw {
    fn id(&self) -> &'static str {
        "call-timer-redraw"
    }

    fn summary(&self) -> &'static str {
        "refreshes the voice status row when the displayed call time changes"
    }

    fn requires(&self) -> &'static [Need] {
        &[Need::Kit(KitId::Frames)]
    }

    fn locate(&self, image: &MainImage, _kits: &Kits, _found: &mut Found) -> Located {
        let sites: Vec<usize> = ROW_PARTS
            .iter()
            .flat_map(|part| image.lea_references(&image.find_data(part)))
            .collect();
        let rows: Vec<usize> = image
            .functions_holding(&sites)
            .into_iter()
            .map(|function| function.start)
            .filter(|&start| {
                image
                    .code(start, ROW_DECODE)
                    .is_some_and(|code| is_status_row(&decode(code, start)))
            })
            .collect();

        match rows[..] {
            [row] => Located::At(row),
            [] => Located::NotFound,
            _ => Located::Ambiguous,
        }
    }

    unsafe fn install(
        &self,
        target: *mut u8,
        _kits: &Kits,
        _found: &Found,
    ) -> Result<InlineHook, HookError> {
        unsafe {
            InlineHook::install_with(target, row_detour as *const u8, |trampoline| {
                ROW_ORIGINAL.store(trampoline as usize, Ordering::Release);
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use serde_json::json;

    use super::*;
    use crate::hooks::frames::{CALL_LEN, SLOT_DISPLACEMENT_AT};

    const CODE_LEN: usize = 0x800;
    const LEA_AT: usize = 0x200;
    const KEY_AT: usize = 0x10;
    const TABLE_AT: usize = 0x100;
    const SLOT_AT: usize = 0x180;
    const LOOKUP: usize = 0x7000;
    const PATH: &str = "/opt/phoenix/bin/discord-phoenix";
    const ROW_AT: usize = 0xe73_edcf;
    const ROW: &str = "55 41 57 41 56 41 55 41 54 53 48 81 ec 00 10 00 00 48 c7 04 24 00 00 00 00 48 81 ec \
         98 02 00 00 44 89 4c 24 0c 44 89 44 24 04 48 89 4c 24 10 49 89 d6 48 89 f5 49 89 fc \
         4c 8b bc 24 d0 12 00 00 48 89 d7 ff 15 a0 e2 65 0b 48 89 44 24 18 4c 8b ac 24 e0 12 \
         00 00 48 8b 9c 24 d8 12 00 00 41 8a 47 20 88 44 24 08 3c 02 75 32 4c 8b 7c 24 18 4c \
         89 ff 48 8b 74 24 10 ff 15 ec 8b 75 0b 88 44 24 08 0f b6 c8 0f b6 54 24 0c 48 8d bc \
         24 70 0b 00 00 4c 89 fe ff 15 d7 8b 75 0b eb 19 41 0f 10 07 41 0f 10 4f 10 0f 29 8c \
         24 80 0b 00 00 0f 29 84 24 70 0b 00 00 48 8d 94 24 70 0b 00 00 48 8b 42 10 48 89 44 \
         24 30 66 0f 6f 02 66 0f 7f 44 24 20 8a 42 18 88 44 24 02 8a 42 19 88 44 24 03 48 8d \
         84 24 f0 08 00 00 c6 00 01 c6 42 08 18 48 89 5a 10 4c 89 6a 18 c6 02 02 4c 8d 84 24 \
         70 05 00 00 49 89 00 4c 8d 0d 67 59 f0 0a 48 8d bc 24 f0 01 00 00 4c 8b ac 24 e8 12 \
         00 00 4c 89 ee 48 8b 9c 24 f0 12 00 00 48 89 d9 ff 15 e3 a8 74 0b";

    const SHAPE_AFTER_LEA: [u8; 51] = [
        0x4c, 0x8b, 0x3c, 0xc1, 0x48, 0x89, 0xd7, 0xff, 0x15, 0, 0, 0, 0, 0x49, 0x89, 0xc4, 0x48,
        0x89, 0x04, 0x24, 0x4c, 0x89, 0xff, 0x4c, 0x89, 0xf6, 0xff, 0x15, 0, 0, 0, 0, 0x49, 0x89,
        0xd0, 0x49, 0x83, 0xc4, 0x10, 0x4c, 0x89, 0xe7, 0x4c, 0x89, 0xfe, 0x4c, 0x89, 0xf2, 0x48,
        0x89, 0xc1,
    ];

    fn put(buffer: &mut [u8], at: usize, bytes: &[u8]) {
        buffer[at..at + bytes.len()].copy_from_slice(bytes);
    }

    fn relative(from_next: usize, to: usize) -> [u8; 4] {
        (to.wrapping_sub(from_next) as i32).to_le_bytes()
    }

    fn image_over(memory: &mut [u8], with_shape: bool) -> MainImage {
        let code = memory.as_ptr() as usize;
        let data = code + CODE_LEN;
        let key = data + KEY_AT;
        let table = (data + TABLE_AT).next_multiple_of(WORD);
        let slot = (data + SLOT_AT).next_multiple_of(WORD);
        let lea = code + LEA_AT;
        let call = lea + LOOKUP_CALL_AT;

        put(memory, LEA_AT, &[0x48, 0x8d, 0x0d]);
        put(memory, LEA_AT + 3, &relative(lea + 7, table));

        if with_shape {
            put(memory, LEA_AT + 7, &SHAPE_AFTER_LEA);
        }

        put(memory, LEA_AT + LOOKUP_CALL_AT, &[0xff, 0x15]);
        put(
            memory,
            LEA_AT + LOOKUP_CALL_AT + SLOT_DISPLACEMENT_AT,
            &relative(call + CALL_LEN, slot),
        );
        put(
            memory,
            CODE_LEN + KEY_AT,
            b"DESKTOP_NO_VOICE_ENGINECONNECTION_STATUS_VOICE_CONNECTED",
        );
        put(memory, table - code, &(key).to_le_bytes());
        put(
            memory,
            table - code + WORD,
            &(key + "DESKTOP_NO_VOICE_ENGINE".len()).to_le_bytes(),
        );
        put(memory, slot - code, &LOOKUP.to_le_bytes());

        let maps = format!(
            "{code:x}-{data:x} r-xp 0 00:00 1  {PATH}\n{data:x}-{end:x} r--p 0 00:00 1  {PATH}\n",
            end = data + CODE_LEN,
        );

        MainImage::from_maps(PathBuf::from(PATH), &maps).unwrap()
    }

    #[test]
    fn finds_the_lookup_call_from_the_status_key_table() {
        let mut memory = vec![0x90_u8; CODE_LEN * 2];

        let image = image_over(&mut memory, true);
        let code = memory.as_ptr() as usize;

        assert_eq!(
            resolve(&image),
            Some(StatusLookup {
                call: code + LEA_AT + LOOKUP_CALL_AT,
                lookup: LOOKUP,
            })
        );
    }

    #[test]
    fn a_table_read_of_another_shape_resolves_nothing() {
        let mut memory = vec![0x90_u8; CODE_LEN * 2];

        let image = image_over(&mut memory, false);

        assert_eq!(resolve(&image), None);
    }

    #[test]
    fn elapsed_time_reads_as_a_stopwatch_or_in_minutes() {
        assert_eq!(elapsed_label(Duration::from_secs(7), true), "0:07");
        assert_eq!(elapsed_label(Duration::from_secs(754), true), "12:34");
        assert_eq!(elapsed_label(Duration::from_secs(3723), true), "1:02:03");
        assert_eq!(elapsed_label(Duration::from_secs(754), false), "12 min");
        assert_eq!(
            elapsed_label(Duration::from_secs(3723), false),
            "1 h 02 min"
        );
    }

    #[test]
    fn redraws_follow_the_displayed_unit_and_call_changes() {
        let call = Call {
            started_at: 10_250,
            seconds: true,
        };
        let minutes = Call {
            seconds: false,
            ..call
        };
        let timed = |call, now| Tick::new(Some(call), true, now);

        assert_eq!(timed(call, 10_250), timed(call, 11_249));
        assert_ne!(timed(call, 10_250), timed(call, 11_250));
        assert_ne!(timed(call, 10_250), timed(minutes, 10_250));
        assert_eq!(timed(minutes, 10_250), timed(minutes, 70_249));
        assert_ne!(timed(minutes, 10_250), timed(minutes, 70_250));
        assert_ne!(timed(call, 10_250), Tick::new(None, true, 10_250));
    }

    #[test]
    fn the_row_keeps_looking_for_its_call_while_the_plugin_is_on() {
        let awaiting = |now| Tick::new(None, true, now);
        let off = Tick::new(None, false, 10_250);

        assert!(awaiting(10_250).pending(false));
        assert_eq!(awaiting(10_250), awaiting(10_999));
        assert_ne!(awaiting(10_250), awaiting(11_000));
        assert!(!off.pending(false));
        assert!(off.pending(true));
    }

    #[test]
    fn the_status_keeps_its_own_words_and_gains_the_time() {
        let call = Call {
            started_at: 10_000,
            seconds: true,
        };

        assert_eq!(
            timed_label("Voice Connected", call, 75_000),
            "Voice Connected · 1:05"
        );
        assert_eq!(
            timed_label("Voice Connected", call, 5_000),
            "Voice Connected · 0:00"
        );
    }

    #[test]
    fn the_plugins_answer_gives_the_call() {
        assert_eq!(
            read_call(&json!({ "channel_id": "1", "started_at": 42, "seconds": false })),
            Some(Call {
                started_at: 42,
                seconds: false,
            })
        );
        assert_eq!(read_call(&Value::Null), None);
    }

    #[test]
    fn only_the_connected_statuses_are_timed() {
        assert!(is_connected_key(
            VOICE_CONNECTED.as_ptr(),
            VOICE_CONNECTED.len()
        ));
        assert!(is_connected_key(
            VIDEO_CONNECTED.as_ptr(),
            VIDEO_CONNECTED.len()
        ));

        let other = b"CONNECTION_STATUS_RTC_CONNECTING__";

        assert!(!is_connected_key(other.as_ptr(), VOICE_CONNECTED.len()));
        assert!(!is_connected_key(std::ptr::null(), 0));
    }

    fn row(hex: &str) -> Vec<Instruction> {
        let bytes: Vec<u8> = hex
            .split_whitespace()
            .map(|byte| u8::from_str_radix(byte, 16).unwrap())
            .collect();

        decode(&bytes, ROW_AT)
    }

    #[test]
    fn the_status_row_reads_its_status_and_passes_window_and_app_on() {
        let other_tag = ROW.replace(
            "41 8a 47 20 88 44 24 08 3c 02",
            "41 8a 47 20 88 44 24 08 3c 03",
        );
        let other_window = ROW.replace("4c 8b ac 24 e8 12 00 00", "4c 8b ac 24 e0 12 00 00");
        let deeper_frame = ROW.replace("48 81 ec 98 02 00 00", "48 81 ec 90 02 00 00");
        let app_dropped = ROW.replace("48 89 d9 ff 15", "48 89 c1 ff 15");

        assert!(is_status_row(&row(ROW)));
        assert!(!is_status_row(&row(&other_tag)));
        assert!(!is_status_row(&row(&other_window)));
        assert!(!is_status_row(&row(&deeper_frame)));
        assert!(!is_status_row(&row(&app_dropped)));
    }
}
