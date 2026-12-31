use std::{
    collections::HashMap,
    ffi::c_void,
    panic::catch_unwind,
    sync::OnceLock,
    time::{Duration, Instant},
};

use iced_x86::{Instruction, MemorySize, Mnemonic, OpKind, Register};
use parking_lot::Mutex;
use serde_json::Value;
use vibecord_control::{Request, Response, known::member_counts};

use super::{
    asm::{
        self, WORD, behind_thunk, call_target, decode, decode_at, direct_call_target,
        first_call_of, general_register, is_slot_call, offset_from, only, read_word,
        slot_call_target, table_target, writes_its_first_operand,
    },
    control_feed::{Answer, Due, Pace, Schedule, Source, nudge, settle_owed_redraw},
    ffi::{Interner, Original, SCRATCH_BYTES, Scratch, function},
    frames,
    kits::{KitId, Kits},
    main_thread, plugin_switches,
    settings_view::{MessageDefault, ViewKit, message_hash, static_default},
    theme_colours::ThemeNames,
};
use crate::{
    hook::{HookError, InlineHook},
    image::{Located, MainImage},
    parts::Part,
    registry::{Found, Hook, Need},
    scan::Pattern,
};

const REFERRAL_ANCHOR: &[u8] = b"member-list-referral-embed";
const HEADING_TYPE_NAME: &[u8] = b"leyline::hosted::display::Heading";
const BODY_VARIANT_NAME: &[u8] = b"body-xs/medium";
const HEADING_VARIANT_PREFIX: &[u8] = b"heading-";
const MUTED_TOKEN: &[u8] = b"text-muted";
const SERVER_TARGET_TAG: u64 = 1;
const GDM_TARGET_TAG: u64 = 2;
const DEFAULT_COLOUR_TAG: u64 = 1;
const ANY_ELEMENT_BYTES: usize = 0x20;
const BANNER_PADDING: [f32; 4] = [0.75, 1.0, 0.25, 1.0];
const HEADING_NAME_STORE_REACH: usize = 4;
const HEADING_FUNCTION_REACH: usize = 0x200;
const HEADING_CHILD_MAX_BYTES: usize = 0x100;
const HEADING_MAKER_MAX_BYTES: usize = 0x100;
const HEADING_BEFORE_BYTES: usize = 0x80;
const HEADING_LOCATION_REACH: usize = 4;
const HEADING_MIN_VOTES: usize = 2;
const RESYNC_OFFSETS: usize = 16;
const VARIANT_ENTRY_BYTES: usize = 5 * WORD;
const MOST_VARIANT_STEPS: usize = 48;
const MIN_VARIANT_NAME_LEN: usize = 4;
const MAX_VARIANT_NAME_LEN: usize = 32;
const VTABLE_SIZE_AT: usize = WORD;
const VTABLE_ALIGN_AT: usize = 2 * WORD;
const VTABLE_CALL_AT: usize = 3 * WORD;
const VTABLE_CALL_MUT_AT: usize = 4 * WORD;
const WRAPPER_MAX_BYTES: usize = 0x180;
const JUMP_SPILL_REACH: usize = 4;
const COLOUR_LOAD_REACH: usize = 20;
const MOST_COLOUR_ARMS: usize = 16;
const ARM_DECODE_LEN: usize = 0x20;
const FLEX_NONE_TAIL: &str = "b9 ff ff ff ff 48 89 88";
const FLEX_NONE_MAX_BYTES: usize = 0x100;
const STYLE_DECODE_BYTES: usize = 0x60;
const LABEL_STRINGS_KEPT: usize = 0x4000;
const GUILDS_KEPT: usize = 256;
const DRAWN_PACE: Pace = Pace {
    fresh_for: Duration::from_secs(2),
    retry_after: Duration::from_secs(1),
};
const WATCH_PACE: Pace = Pace {
    fresh_for: Duration::from_secs(5),
    retry_after: Duration::from_secs(1),
};

#[repr(C)]
#[derive(Clone, Copy, Debug)]
struct ReferralTarget {
    tag: u64,
    id: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MutedColour {
    pub field_offset: usize,
    pub tag: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HeadingKit {
    pub make: usize,
    pub append: usize,
    pub variant: u32,
    pub muted: Option<MutedColour>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Kit {
    pub target: usize,
    pub view: ViewKit,
    pub heading: HeadingKit,
    pub flex_none: Option<usize>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GuildCounts {
    pub online: Option<u64>,
    pub total: Option<u64>,
}

type ReferralFn =
    extern "C-unwind" fn(*mut u8, *const ReferralTarget, *mut c_void, *mut c_void) -> *mut u8;
type MakeDiv = extern "C-unwind" fn(*mut u8, *const c_void) -> *mut u8;
type Restyle = extern "C-unwind" fn(*mut u8, *mut u8) -> *mut u8;
type Combine = extern "C-unwind" fn(*mut u8, *mut u8, *mut u8) -> *mut u8;
type MakeHeading = extern "C-unwind" fn(*mut u8, u32, *mut u8) -> *mut u8;
type Translate =
    extern "C-unwind" fn(*mut u8, *const u8, usize, u64, *const MessageDefault) -> *mut u8;

static KIT: OnceLock<Kit> = OnceLock::new();
static ORIGINAL: Original<ReferralFn> = Original::new();
static LABELS: Interner = Interner::new(LABEL_STRINGS_KEPT);
static STATE: Mutex<Option<CountsState>> = Mutex::new(None);
static COUNTS_SOURCE: CountsSource = CountsSource;

#[derive(Default)]
struct CountsState {
    active_guild: u64,
    asked_guild: u64,
    drawn: Option<(u64, Option<GuildCounts>)>,
    counts: HashMap<u64, Option<GuildCounts>>,
    schedule: Schedule,
    switch_pending: bool,
}

struct CountsSource;

impl CountsState {
    fn select_guild(&mut self, guild: u64) -> (Option<GuildCounts>, bool) {
        let changed = self.active_guild != guild;

        if changed {
            self.active_guild = guild;
            self.switch_pending = true;
        }

        let current = self.counts.get(&guild).copied().flatten();

        self.drawn = Some((guild, current));

        let newly_wanted = self.schedule.want();

        (current, changed || newly_wanted)
    }

    fn due(&self, can_redraw: bool, now: Instant) -> Option<Due> {
        if self.active_guild == 0 || self.schedule.is_asking() {
            return None;
        }

        if self.switch_pending && !self.schedule.is_failing() {
            return Some(Due::calmly(now));
        }

        let active_shown = self
            .counts
            .get(&self.active_guild)
            .copied()
            .flatten()
            .is_some();
        let watched = (can_redraw && active_shown)
            .then(|| self.schedule.rests_until(WATCH_PACE).unwrap_or(now));

        self.schedule
            .due_at(DRAWN_PACE, now)
            .into_iter()
            .chain(watched)
            .min()
            .map(Due::calmly)
    }

    fn take_question(&mut self, now: Instant) -> Option<Request> {
        if self.active_guild == 0 {
            return None;
        }

        self.schedule.begin(now);
        self.switch_pending = false;
        self.asked_guild = self.active_guild;

        Some(Request::Query {
            plugin: member_counts::ID.to_owned(),
            question: format!("{} {}", member_counts::COUNTS, self.asked_guild),
        })
    }

    fn learn(&mut self, answer: &Value, now: Instant) -> bool {
        let guild = self.asked_guild;
        let parsed = parse_counts(answer);

        self.schedule.answered(now);

        if guild == 0 {
            return false;
        }

        if self.counts.len() >= GUILDS_KEPT && !self.counts.contains_key(&guild) {
            self.counts.clear();
        }

        self.counts.insert(guild, parsed);

        if let Some((drawn_guild, drawn_counts)) = self.drawn
            && drawn_guild == guild
            && drawn_counts != parsed
        {
            self.drawn = Some((drawn_guild, parsed));

            return true;
        }

        false
    }
}

impl Source for CountsSource {
    fn name(&self) -> &'static str {
        "member counts"
    }

    fn due(&self, now: Instant) -> Option<Due> {
        STATE.lock().as_ref()?.due(main_thread::available(), now)
    }

    fn question(&self, now: Instant) -> Option<Request> {
        STATE
            .lock()
            .get_or_insert_with(CountsState::default)
            .take_question(now)
    }

    fn answered(&self, now: Instant, response: Response) -> Answer {
        let Response::Answer { answer } = response else {
            return Answer::NotUnderstood;
        };

        let changed = STATE
            .lock()
            .get_or_insert_with(CountsState::default)
            .learn(&answer, now);

        if changed {
            Answer::Changed
        } else {
            Answer::Unchanged
        }
    }

    fn failed(&self, now: Instant) -> bool {
        let mut state = STATE.lock();

        let state = state.get_or_insert_with(CountsState::default);

        state.switch_pending = false;

        state.schedule.failed(now)
    }
}

pub fn parse_counts(answer: &Value) -> Option<GuildCounts> {
    let object = answer.as_object()?;
    let online = object.get("online").and_then(Value::as_u64);
    let total = object.get("total").and_then(Value::as_u64);

    if online.is_none() && total.is_none() {
        return None;
    }

    Some(GuildCounts { online, total })
}

pub fn format_number(value: u64) -> String {
    let digits = value.to_string();
    let len = digits.len();
    let mut formatted = String::with_capacity(len + len / 3);

    for (index, ch) in digits.chars().enumerate() {
        if index > 0 && (len - index).is_multiple_of(3) {
            formatted.push(',');
        }

        formatted.push(ch);
    }

    formatted
}

pub fn format_counts(counts: GuildCounts) -> Option<String> {
    let online = counts
        .online
        .map(|count| format!("● {} online", format_number(count)));
    let total = counts.total.map(|count| {
        let unit = if count == 1 { "member" } else { "members" };

        format!("○ {} {unit}", format_number(count))
    });

    match (online, total) {
        (Some(online), Some(total)) => Some(format!("{online}  {total}")),
        (Some(online), None) => Some(online),
        (None, Some(total)) => Some(total),
        (None, None) => None,
    }
}

fn label_text(text: &str) -> Option<(&'static str, &'static str)> {
    let key = format!("VIBECORD_MEMBER_COUNTS_{:016X}", message_hash(text));

    LABELS.get(&key).zip(LABELS.get(text))
}

fn counts_for_guild(guild: u64) -> Option<GuildCounts> {
    settle_owed_redraw();

    let (counts, notify) = {
        let mut state = STATE.lock();

        state
            .get_or_insert_with(CountsState::default)
            .select_guild(guild)
    };

    if notify {
        nudge(&COUNTS_SOURCE);
    }

    counts
}

fn writes_register(instruction: &Instruction, register: Register) -> bool {
    instruction.op_count() > 0
        && instruction.op0_kind() == OpKind::Register
        && writes_its_first_operand(instruction)
        && general_register(instruction.op0_register()).map(|(full, _)| full)
            == general_register(register).map(|(full, _)| full)
}

fn is_immediate(kind: OpKind) -> bool {
    matches!(
        kind,
        OpKind::Immediate8
            | OpKind::Immediate16
            | OpKind::Immediate32
            | OpKind::Immediate8to64
            | OpKind::Immediate32to64
    )
}

fn kept_register_of(code: &[Instruction], until: usize, argument: Register) -> Option<Register> {
    code[..until].iter().find_map(|instruction| {
        (instruction.mnemonic() == Mnemonic::Mov
            && instruction.op0_kind() == OpKind::Register
            && instruction.op1_kind() == OpKind::Register
            && instruction.op1_register() == argument
            && asm::KEPT_REGISTERS.contains(&instruction.op0_register()))
        .then(|| instruction.op0_register())
    })
}

pub fn is_referral_builder(code: &[Instruction]) -> bool {
    let Some(entry) = first_call_of(code) else {
        return false;
    };

    if !entry.keeps(&[Register::RDI, Register::RSI, Register::RDX]) {
        return false;
    }

    let reads_cx = code[..entry.at].iter().any(|instruction| {
        instruction.mnemonic() == Mnemonic::Mov
            && instruction.op1_kind() == OpKind::Memory
            && offset_from(instruction, Register::RCX) == Some(0)
    });

    if !reads_cx {
        return false;
    }

    let Some(out_reg) = kept_register_of(code, entry.at, Register::RDI) else {
        return false;
    };
    let Some(target_reg) = kept_register_of(code, entry.at, Register::RSI) else {
        return false;
    };

    let mut reads_tag = false;
    let mut compares_gdm = false;
    let mut reads_id = false;
    let mut stores_none = false;
    let mut stores_some_lo = false;
    let mut stores_some_hi = false;
    let mut returns_out = false;

    for (at, instruction) in code.iter().enumerate() {
        if instruction.mnemonic() == Mnemonic::Mov
            && instruction.op0_kind() == OpKind::Register
            && instruction.op1_kind() == OpKind::Memory
        {
            match offset_from(instruction, target_reg) {
                Some(0) => reads_tag = true,
                Some(8) => reads_id = true,
                _ => {}
            }
        }

        if instruction.mnemonic() == Mnemonic::Cmp
            && instruction.op0_kind() == OpKind::Register
            && is_immediate(instruction.op1_kind())
            && instruction.immediate(1) == GDM_TARGET_TAG
        {
            compares_gdm = true;
        }

        if instruction.mnemonic() == Mnemonic::Mov
            && instruction.op0_kind() == OpKind::Memory
            && offset_from(instruction, out_reg) == Some(0)
            && is_immediate(instruction.op1_kind())
            && instruction.immediate(1) == 0
        {
            stores_none = true;
        }

        if matches!(instruction.mnemonic(), Mnemonic::Movups | Mnemonic::Movaps)
            && instruction.op0_kind() == OpKind::Memory
        {
            match offset_from(instruction, out_reg) {
                Some(0) => stores_some_lo = true,
                Some(0x10) => stores_some_hi = true,
                _ => {}
            }
        }

        if instruction.mnemonic() == Mnemonic::Ret
            && code[at.saturating_sub(12)..at].iter().any(|before| {
                before.mnemonic() == Mnemonic::Mov
                    && before.op0_kind() == OpKind::Register
                    && before.op0_register() == Register::RAX
                    && before.op1_kind() == OpKind::Register
                    && before.op1_register() == out_reg
            })
        {
            returns_out = true;
        }
    }

    reads_tag
        && compares_gdm
        && reads_id
        && stores_none
        && stores_some_lo
        && stores_some_hi
        && returns_out
}

fn resolve_referral(image: &MainImage) -> Option<usize> {
    let anchors = image.find_data(REFERRAL_ANCHOR);
    let sites = image.lea_references(&anchors);
    let function = only(image.functions_holding(&sites))?;
    let code = image.function_code(function.start)?;

    is_referral_builder(&code).then_some(function.start)
}

fn decode_function(image: &MainImage, at: usize, bytes: usize) -> Vec<Instruction> {
    decode_at(image, at, bytes)
        .into_iter()
        .take_while(|instruction| instruction.mnemonic() != Mnemonic::Ret)
        .collect()
}

fn decode_before(image: &MainImage, site: usize, bytes: usize) -> Vec<Instruction> {
    let Some((from, window)) = image.code_before(site, bytes) else {
        return Vec::new();
    };

    (0..RESYNC_OFFSETS.min(window.len()))
        .find_map(|skip| {
            let decoded = decode(&window[skip..], from + skip);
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

fn div_size_of(image: &MainImage, flex_column: usize) -> Option<u32> {
    decode_function(image, flex_column, STYLE_DECODE_BYTES)
        .iter()
        .rev()
        .find(|instruction| {
            instruction.mnemonic() == Mnemonic::Mov
                && instruction.op0_kind() == OpKind::Register
                && instruction.op0_register() == Register::EDX
                && instruction.op1_kind() == OpKind::Immediate32
        })
        .map(Instruction::immediate32)
}

fn names_heading_element(image: &MainImage, site: usize) -> bool {
    decode_at(image, site, HEADING_NAME_STORE_REACH * 15)
        .iter()
        .take(HEADING_NAME_STORE_REACH)
        .any(|store| {
            store.mnemonic() == Mnemonic::Mov
                && store.op0_kind() == OpKind::Memory
                && is_immediate(store.op1_kind())
                && store.immediate(1) == HEADING_TYPE_NAME.len() as u64
        })
}

fn heading_into_any(image: &MainImage) -> Option<usize> {
    let names = image.find_data(HEADING_TYPE_NAME);

    let mut found: Vec<usize> = image
        .lea_references(&names)
        .into_iter()
        .filter(|&site| names_heading_element(image, site))
        .filter_map(|site| {
            let function = asm::function_containing(image, site, HEADING_FUNCTION_REACH)?;
            let size = decode_function(image, function, site - function)
                .iter()
                .find(|instruction| {
                    instruction.mnemonic() == Mnemonic::Mov
                        && instruction.op0_kind() == OpKind::Register
                        && instruction.op0_register() == Register::EDX
                        && instruction.op1_kind() == OpKind::Immediate32
                })?
                .immediate32() as usize;

            (size > 0 && size <= SCRATCH_BYTES).then_some(function)
        })
        .collect();

    found.sort_unstable();
    found.dedup();

    match found[..] {
        [function] => Some(function),
        _ => None,
    }
}

pub fn is_div_child_of(
    code: &[Instruction],
    slot_target: impl Fn(&Instruction) -> Option<usize>,
    into_any: usize,
    div_size: u32,
) -> bool {
    let Some((call_at, target)) = code
        .iter()
        .enumerate()
        .find_map(|(at, instruction)| Some((at, slot_target(instruction)?)))
    else {
        return false;
    };

    if target != into_any {
        return false;
    }

    let has_location = code[call_at.saturating_sub(HEADING_LOCATION_REACH)..call_at]
        .iter()
        .any(|instruction| {
            instruction.mnemonic() == Mnemonic::Lea && instruction.is_ip_rel_memory_operand()
        });
    let copy = code
        .iter()
        .rev()
        .find(|instruction| {
            instruction.mnemonic() == Mnemonic::Mov
                && instruction.op0_kind() == OpKind::Register
                && instruction.op0_register() == Register::EDX
                && instruction.op1_kind() == OpKind::Immediate32
        })
        .map(Instruction::immediate32);

    has_location && copy == Some(div_size)
}

fn heading_children(image: &MainImage, into_any: usize, div_size: u32) -> Vec<usize> {
    let slots = image.words_within(into_any..into_any + 1);

    image
        .functions_holding(&image.call_references(&slots))
        .into_iter()
        .filter(|function| function.len() <= HEADING_CHILD_MAX_BYTES)
        .filter(|function| {
            let code = decode_function(image, function.start, function.len());

            is_div_child_of(
                &code,
                |instruction| slot_call_target(image, instruction),
                into_any,
                div_size,
            )
        })
        .map(|function| function.start)
        .collect()
}

pub fn is_heading_new(code: &[Instruction]) -> bool {
    let Some(ret_at) = code
        .iter()
        .position(|instruction| instruction.mnemonic() == Mnemonic::Ret)
    else {
        return false;
    };
    let body = &code[..ret_at];

    let is_leaf = body
        .iter()
        .all(|instruction| instruction.mnemonic() != Mnemonic::Call);
    let returns_out = body.iter().any(|instruction| {
        instruction.mnemonic() == Mnemonic::Mov
            && instruction.op0_kind() == OpKind::Register
            && instruction.op0_register() == Register::RAX
            && instruction.op1_kind() == OpKind::Register
            && instruction.op1_register() == Register::RDI
    });
    let reads_text_head = body.iter().any(|instruction| {
        matches!(instruction.mnemonic(), Mnemonic::Movups | Mnemonic::Movaps)
            && instruction.op1_kind() == OpKind::Memory
            && offset_from(instruction, Register::RDX) == Some(0)
    });
    let reads_text_tail = body.iter().any(|instruction| {
        instruction.mnemonic() == Mnemonic::Mov
            && instruction.op1_kind() == OpKind::Memory
            && offset_from(instruction, Register::RDX) == Some(2 * WORD)
    });
    let stores_variant = body.iter().any(|instruction| {
        instruction.mnemonic() == Mnemonic::Mov
            && instruction.op0_kind() == OpKind::Memory
            && instruction.memory_base() == Register::RDI
            && instruction.memory_size() == MemorySize::UInt16
            && instruction.op1_kind() == OpKind::Register
            && instruction.op1_register() == Register::SI
    });

    is_leaf && returns_out && reads_text_head && reads_text_tail && stores_variant
}

fn vote<T: Copy + Eq + std::hash::Hash>(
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

fn is_variant_name(bytes: &[u8]) -> bool {
    (MIN_VARIANT_NAME_LEN..=MAX_VARIANT_NAME_LEN).contains(&bytes.len())
        && bytes
            .iter()
            .all(|byte| byte.is_ascii_lowercase() || matches!(byte, b'-' | b'/'))
}

fn variant_name_at(image: &MainImage, entry: usize) -> Option<&'static [u8]> {
    let pointer = read_word(image, entry)?;
    let len = read_word(image, entry + WORD)?;

    if !(MIN_VARIANT_NAME_LEN..=MAX_VARIANT_NAME_LEN).contains(&len) {
        return None;
    }

    let text = image.readable(pointer, len)?;

    is_variant_name(text).then_some(text)
}

fn typography_variant(image: &MainImage, name: &[u8]) -> Option<(usize, u32)> {
    let mut found: Vec<(usize, u32)> = image
        .find_data(name)
        .into_iter()
        .flat_map(|text| image.words_within(text..text + 1))
        .filter(|&entry| read_word(image, entry + WORD) == Some(name.len()))
        .filter_map(|entry| {
            let mut index = 0_u32;
            let mut cursor = entry;

            for _ in 0..MOST_VARIANT_STEPS {
                match cursor.checked_sub(VARIANT_ENTRY_BYTES) {
                    Some(earlier) if variant_name_at(image, earlier).is_some() => {
                        cursor = earlier;
                        index += 1;
                    }

                    _ => break,
                }
            }

            let first = variant_name_at(image, cursor)?;

            (index > 0 && first.starts_with(HEADING_VARIANT_PREFIX)).then_some((cursor, index))
        })
        .collect();

    found.sort_unstable();
    found.dedup();

    match found[..] {
        [only] => Some(only),
        _ => None,
    }
}

fn fn_vtable_call(image: &MainImage, address: usize) -> Option<usize> {
    let size = read_word(image, address + VTABLE_SIZE_AT)?;
    let align = read_word(image, address + VTABLE_ALIGN_AT)?;
    let call_once = read_word(image, address + VTABLE_CALL_AT)?;
    let call_mut = read_word(image, address + VTABLE_CALL_MUT_AT)?;

    let valid = size == WORD && align == WORD && call_once == call_mut && image.is_code(call_once);

    valid.then_some(call_once)
}

fn jump_tables_with_spills(code: &[Instruction]) -> Vec<(usize, usize, Register)> {
    let mut found = Vec::new();

    for (at, lea) in code.iter().enumerate() {
        if lea.mnemonic() != Mnemonic::Lea || !lea.is_ip_rel_memory_operand() {
            continue;
        }

        let Some([load, add]) = code.get(at + 1..at + 3) else {
            continue;
        };

        let table = lea.op0_register();
        let entry = load.op0_register();
        let index_reg = load.memory_index();

        let loads_entry = load.mnemonic() == Mnemonic::Movsxd
            && load.memory_base() == table
            && load.memory_index_scale() == size_of::<i32>() as u32
            && index_reg != Register::None;
        let adds_base = add.mnemonic() == Mnemonic::Add
            && add.op0_register() == entry
            && add.op1_register() == table;

        if !(loads_entry && adds_base) {
            continue;
        }

        let jumps = code
            .get(at + 3..)
            .into_iter()
            .flatten()
            .take(JUMP_SPILL_REACH)
            .any(|next| next.mnemonic() == Mnemonic::Jmp && next.op0_register() == entry);

        if jumps {
            found.push((at, lea.ip_rel_memory_address() as usize, index_reg));
        }
    }

    found
}

fn arm_theme_field(code: &[Instruction], default_field: Option<usize>) -> Option<usize> {
    for instruction in code.iter().take(4) {
        if matches!(instruction.mnemonic(), Mnemonic::Mov | Mnemonic::Add)
            && instruction.op0_kind() == OpKind::Register
            && is_immediate(instruction.op1_kind())
        {
            return usize::try_from(instruction.immediate(1)).ok();
        }

        if instruction.mnemonic() == Mnemonic::Mov
            && instruction.op0_kind() == OpKind::Register
            && instruction.op1_kind() == OpKind::Memory
            && instruction.memory_index() != Register::None
        {
            return default_field;
        }
    }

    None
}

fn heading_colour_offset(
    code: &[Instruction],
    table_at: usize,
    index_reg: Register,
) -> Option<usize> {
    let mut heading_regs = vec![Register::RSI];

    for instruction in &code[..table_at] {
        if instruction.mnemonic() == Mnemonic::Mov
            && instruction.op0_kind() == OpKind::Register
            && instruction.op1_kind() == OpKind::Register
            && heading_regs.contains(&instruction.op1_register())
        {
            heading_regs.push(instruction.op0_register());
        }
    }

    let wanted = general_register(index_reg).map(|(full, _)| full)?;

    let mut tracked = vec![wanted];

    for instruction in code[table_at.saturating_sub(COLOUR_LOAD_REACH)..table_at]
        .iter()
        .rev()
    {
        if instruction.mnemonic() == Mnemonic::Mov
            && instruction.op0_kind() == OpKind::Register
            && instruction.op1_kind() == OpKind::Register
            && let Some((dst, _)) = general_register(instruction.op0_register())
            && tracked.contains(&dst)
            && let Some((src, _)) = general_register(instruction.op1_register())
        {
            tracked.push(src);
        }

        if instruction.mnemonic() == Mnemonic::Mov
            && instruction.op0_kind() == OpKind::Register
            && instruction.op1_kind() == OpKind::Memory
            && let Some((dst, _)) = general_register(instruction.op0_register())
            && tracked.contains(&dst)
            && heading_regs.contains(&instruction.memory_base())
            && instruction.memory_index() == Register::None
        {
            return usize::try_from(instruction.memory_displacement64()).ok();
        }
    }

    None
}

fn heading_new_initialises_colour(heading_new: &[Instruction], offset: usize) -> bool {
    heading_new.iter().any(|instruction| {
        instruction.mnemonic() == Mnemonic::Mov
            && instruction.op0_kind() == OpKind::Memory
            && offset_from(instruction, Register::RDI) == Some(offset)
            && instruction.memory_size() == MemorySize::UInt32
            && is_immediate(instruction.op1_kind())
            && instruction.immediate(1) == DEFAULT_COLOUR_TAG
    })
}

pub fn muted_colour_in(
    code: &[Instruction],
    heading_new: &[Instruction],
    muted_field: usize,
    arm_at: impl Fn(usize, usize) -> Option<Vec<Instruction>>,
) -> Option<MutedColour> {
    let tables = jump_tables_with_spills(code);

    for (table_at, table, index_reg) in tables {
        let Some(field_offset) = heading_colour_offset(code, table_at, index_reg) else {
            continue;
        };

        if !heading_new_initialises_colour(heading_new, field_offset) {
            continue;
        }

        let default_field = code[table_at.saturating_sub(4)..table_at]
            .iter()
            .rev()
            .find(|instruction| {
                instruction.mnemonic() == Mnemonic::Mov
                    && instruction.op0_kind() == OpKind::Register
                    && is_immediate(instruction.op1_kind())
            })
            .and_then(|instruction| usize::try_from(instruction.immediate(1)).ok());

        let mut tags = Vec::new();

        for arm_index in 0..MOST_COLOUR_ARMS {
            let Some(arm_code) = arm_at(table, arm_index) else {
                break;
            };

            if arm_theme_field(&arm_code, default_field) == Some(muted_field) {
                tags.push(arm_index as u32);
            }
        }

        if let [tag] = tags[..] {
            return Some(MutedColour { field_offset, tag });
        }
    }

    None
}

fn find_heading_stylers(image: &MainImage, table_start: usize) -> Vec<usize> {
    let names = image.find_data(HEADING_TYPE_NAME);
    let mut render_wrappers = Vec::new();

    for function in image.functions_holding(&image.lea_references(&names)) {
        let Some(code) = image.function_code(function.start) else {
            continue;
        };

        for instruction in &code {
            if instruction.mnemonic() == Mnemonic::Lea
                && instruction.is_ip_rel_memory_operand()
                && let Some(wrapper) =
                    fn_vtable_call(image, instruction.ip_rel_memory_address() as usize)
                && image
                    .function_at(wrapper)
                    .is_some_and(|range| range.len() <= WRAPPER_MAX_BYTES)
            {
                render_wrappers.push(wrapper);
            }
        }
    }

    render_wrappers.sort_unstable();
    render_wrappers.dedup();

    let mut heading_renders = Vec::new();

    for wrapper in render_wrappers {
        let Some(code) = image.function_code(wrapper) else {
            continue;
        };

        for instruction in &code {
            if is_slot_call(instruction)
                && let Some(callee) = slot_call_target(image, instruction)
                && let Some(callee_code) = image.function_code(callee)
                && callee_code.iter().any(|ins| {
                    ins.mnemonic() == Mnemonic::Lea
                        && ins.is_ip_rel_memory_operand()
                        && ins.ip_rel_memory_address() as usize == table_start
                })
            {
                heading_renders.push(callee);
            }
        }
    }

    heading_renders.sort_unstable();
    heading_renders.dedup();

    let mut stylers = Vec::new();

    for render in heading_renders {
        let Some(code) = image.function_code(render) else {
            continue;
        };

        if !jump_tables_with_spills(&code).is_empty() {
            stylers.push(render);
        }

        for instruction in &code {
            if let Some(callee) = direct_call_target(instruction)
                && let Some(callee_code) = image.function_code(callee)
                && callee_code.iter().any(|ins| {
                    ins.mnemonic() == Mnemonic::Lea
                        && ins.is_ip_rel_memory_operand()
                        && ins.ip_rel_memory_address() as usize == table_start
                })
                && !jump_tables_with_spills(&callee_code).is_empty()
            {
                stylers.push(callee);
            }
        }
    }

    stylers.sort_unstable();
    stylers.dedup();
    stylers
}

fn resolve_muted_colour(
    image: &MainImage,
    table_start: usize,
    heading_new: usize,
    theme_names: Option<&ThemeNames>,
) -> Option<MutedColour> {
    let muted_field = theme_names?.field_of(MUTED_TOKEN)?;
    let heading_new_code = decode(
        image.code(heading_new, HEADING_MAKER_MAX_BYTES)?,
        heading_new,
    );

    let mut found: Vec<MutedColour> = find_heading_stylers(image, table_start)
        .into_iter()
        .filter_map(|styler| {
            let styler_range = image.function_at(styler)?;
            let styler_code = image.function_code(styler)?;

            muted_colour_in(
                &styler_code,
                &heading_new_code,
                muted_field,
                |table, index| {
                    let target = table_target(image, table, index)?;

                    (target >= styler_range.start && target < styler_range.end)
                        .then(|| decode_at(image, target, ARM_DECODE_LEN))
                },
            )
        })
        .collect();

    found.sort_unstable_by_key(|colour| (colour.field_offset, colour.tag));
    found.dedup();

    match found[..] {
        [only] => Some(only),
        _ => None,
    }
}

fn resolve_heading(
    image: &MainImage,
    div_size: u32,
    theme_names: Option<&ThemeNames>,
) -> Option<HeadingKit> {
    let into_any = heading_into_any(image).part("Heading::into_any")?;
    let children = heading_children(image, into_any, div_size);
    let append = *children.first().part("Div::child<Heading>")?;

    let child_slots: Vec<usize> = children
        .iter()
        .flat_map(|&child| image.words_within(child..child + 1))
        .collect();
    let sites = image.call_references(&child_slots);

    let mut checked: HashMap<usize, bool> = HashMap::new();
    let mut makers = Vec::new();

    for site in sites {
        let before = decode_before(image, site, HEADING_BEFORE_BYTES);

        let Some(target) = before
            .iter()
            .rev()
            .filter_map(|instruction| call_target(image, instruction))
            .find(|&target| {
                *checked.entry(target).or_insert_with(|| {
                    let code = decode_at(image, target, HEADING_MAKER_MAX_BYTES);

                    is_heading_new(&code)
                })
            })
        else {
            continue;
        };

        makers.push(target);
    }

    let make = vote(makers, HEADING_MIN_VOTES).part("Heading::new")?;
    let (table_start, variant) =
        typography_variant(image, BODY_VARIANT_NAME).part("body-xs/medium variant")?;

    let muted =
        resolve_muted_colour(image, table_start, make, theme_names).part("Heading muted colour");

    Some(HeadingKit {
        make,
        append,
        variant,
        muted,
    })
}

pub fn is_flex_none(code: &[Instruction], div_size: u32) -> Option<(usize, usize)> {
    let ret_at = code
        .iter()
        .position(|instruction| instruction.mnemonic() == Mnemonic::Ret)?;
    let body = &code[..ret_at];

    let mut ones = Vec::new();
    let mut basis = None;
    let mut copy_size = None;

    for (at, instruction) in body.iter().enumerate() {
        if instruction.mnemonic() == Mnemonic::Mov
            && instruction.op0_kind() == OpKind::Memory
            && instruction.memory_size() == MemorySize::UInt64
            && is_immediate(instruction.op1_kind())
            && instruction.immediate(1) == 1
            && let Some(offset) = offset_from(instruction, Register::RAX)
        {
            ones.push(offset);
        }

        if instruction.mnemonic() == Mnemonic::Mov
            && instruction.op0_kind() == OpKind::Register
            && instruction.op0_register() == Register::ECX
            && instruction.op1_kind() == OpKind::Immediate32
            && instruction.immediate32() == u32::MAX
            && let Some(next) = body.get(at + 1)
            && next.mnemonic() == Mnemonic::Mov
            && next.op0_kind() == OpKind::Memory
            && next.op1_kind() == OpKind::Register
            && next.op1_register() == Register::RCX
        {
            basis = offset_from(next, Register::RAX);
        }

        if instruction.mnemonic() == Mnemonic::Mov
            && writes_register(instruction, Register::EDX)
            && instruction.op1_kind() == OpKind::Immediate32
        {
            copy_size = Some(instruction.immediate32());
        }
    }

    let [grow, shrink] = ones[..] else {
        return None;
    };

    (shrink == grow + WORD && copy_size == Some(div_size)).then_some((grow, basis?))
}

fn style_mut_reads(image: &MainImage, callee: usize, style_offset: usize) -> bool {
    let target = behind_thunk(image, callee);

    decode_function(image, target, STYLE_DECODE_BYTES)
        .iter()
        .any(|instruction| {
            instruction.mnemonic() == Mnemonic::Mov
                && instruction.op0_kind() == OpKind::Register
                && instruction.op0_register() == Register::RAX
                && instruction.op1_kind() == OpKind::Memory
                && offset_from(instruction, Register::RAX) == Some(style_offset)
        })
}

fn resolve_flex_none(image: &MainImage, view: ViewKit, div_size: u32) -> Option<usize> {
    let style_offset = view.flex?.padding.style;
    let tail = FLEX_NONE_TAIL.parse::<Pattern>().ok()?;

    let mut candidates: Vec<(usize, (usize, usize))> = image
        .find_all(&tail)
        .into_iter()
        .filter_map(|site| {
            let function = image.function_at(site)?;

            if function.len() > FLEX_NONE_MAX_BYTES {
                return None;
            }

            let code = image.function_code(function.start)?;
            let fields = is_flex_none(&code, div_size)?;
            let first_slot = code
                .iter()
                .find(|instruction| is_slot_call(instruction))
                .and_then(|call| slot_call_target(image, call))?;

            style_mut_reads(image, first_slot, style_offset).then_some((function.start, fields))
        })
        .collect();

    candidates.sort_unstable();
    candidates.dedup();

    let (first, fields) = *candidates.first()?;

    candidates
        .iter()
        .all(|(_, other)| *other == fields)
        .then_some(first)
}

pub fn resolve(image: &MainImage, view: ViewKit, theme_names: Option<&ThemeNames>) -> Option<Kit> {
    let target = resolve_referral(image).part("member list referral builder")?;
    let div_size = div_size_of(image, view.picks.column[1]).part("Div size")?;
    let heading = resolve_heading(image, div_size, theme_names)?;
    let flex_none = resolve_flex_none(image, view, div_size).part("Div::flex_none");

    Some(Kit {
        target,
        view,
        heading,
        flex_none,
    })
}

pub fn publish(kit: Kit) {
    let _ = KIT.set(kit);
}

fn build_counts_div(kit: Kit, label: &str) -> Option<Box<Scratch>> {
    let (key, text) = label_text(label)?;

    let mut text_scratch = Scratch::new();
    let mut heading_scratch = Scratch::new();
    let mut div_a = Scratch::new();
    let mut div_b = Scratch::new();

    function::<Translate>(kit.view.translate)(
        text_scratch.at(),
        key.as_ptr(),
        key.len(),
        message_hash(key),
        &static_default(text),
    );
    function::<MakeHeading>(kit.heading.make)(
        heading_scratch.at(),
        kit.heading.variant,
        text_scratch.at(),
    );

    if let Some(muted) = kit.heading.muted {
        unsafe {
            heading_scratch
                .at()
                .add(muted.field_offset)
                .cast::<u32>()
                .write_unaligned(muted.tag);
        }
    }

    function::<MakeDiv>(kit.view.picks.div)(div_a.at(), kit.view.picks.location as *const c_void);

    if let Some(flex_none) = kit.flex_none {
        function::<Restyle>(flex_none)(div_b.at(), div_a.at());
        std::mem::swap(&mut div_a, &mut div_b);
    }

    if let Some(flex) = kit.view.flex {
        function::<Restyle>(flex.gutter)(div_b.at(), div_a.at());
        flex.padding.write_rems(div_b.at(), BANNER_PADDING);
        std::mem::swap(&mut div_a, &mut div_b);
    }

    function::<Combine>(kit.heading.append)(div_b.at(), div_a.at(), heading_scratch.at());

    Some(div_b)
}

fn attach_banner(kit: Kit, out: *mut u8, label: &str) {
    let Some(mut counts_div) = build_counts_div(kit, label) else {
        return;
    };

    let had_referral = unsafe { out.cast::<usize>().read_unaligned() != 0 };

    if !had_referral {
        function::<Restyle>(kit.view.into_any)(out, counts_div.at());

        return;
    }

    let mut counts_any = Scratch::new();
    let mut referral_any = Scratch::new();
    let mut col_a = Scratch::new();
    let mut col_b = Scratch::new();

    function::<Restyle>(kit.view.into_any)(counts_any.at(), counts_div.at());

    unsafe {
        std::ptr::copy_nonoverlapping(out, referral_any.at(), ANY_ELEMENT_BYTES);
    }

    function::<MakeDiv>(kit.view.picks.div)(col_a.at(), kit.view.picks.location as *const c_void);
    function::<Restyle>(kit.view.picks.column[0])(col_b.at(), col_a.at());
    function::<Restyle>(kit.view.picks.column[1])(col_a.at(), col_b.at());

    if let Some(flex_none) = kit.flex_none {
        function::<Restyle>(flex_none)(col_b.at(), col_a.at());
        std::mem::swap(&mut col_a, &mut col_b);
    }

    function::<Combine>(kit.view.picks.child)(col_b.at(), col_a.at(), counts_any.at());
    function::<Combine>(kit.view.picks.child)(col_a.at(), col_b.at(), referral_any.at());
    function::<Restyle>(kit.view.into_any)(out, col_a.at());
}

extern "C-unwind" fn referral_detour(
    out: *mut u8,
    target: *const ReferralTarget,
    window: *mut c_void,
    cx: *mut c_void,
) -> *mut u8 {
    let original = ORIGINAL.get();
    let result = original(out, target, window, cx);

    let _ = catch_unwind(|| {
        frames::remember_main_window(window);

        if !plugin_switches::is_on(member_counts::ID) || out.is_null() || target.is_null() {
            return;
        }

        let target = unsafe { target.read() };

        if target.tag != SERVER_TARGET_TAG || target.id == 0 {
            return;
        }

        let Some(kit) = KIT.get().copied() else {
            return;
        };
        let Some(counts) = counts_for_guild(target.id) else {
            return;
        };
        let Some(label) = format_counts(counts) else {
            return;
        };

        attach_banner(kit, out, &label);
    });

    result
}

pub struct MemberCounts;

impl Hook for MemberCounts {
    fn id(&self) -> &'static str {
        "member-counts"
    }

    fn summary(&self) -> &'static str {
        "draws online and total member counts at the top of a server's member list (Member Counts)"
    }

    fn requires(&self) -> &'static [Need] {
        &[Need::Kit(KitId::MemberCounts)]
    }

    fn locate(&self, _image: &MainImage, kits: &Kits, _found: &mut Found) -> Located {
        kits.member_counts
            .map_or(Located::NotFound, |kit| Located::At(kit.target))
    }

    unsafe fn install(
        &self,
        target: *mut u8,
        _kits: &Kits,
        _found: &Found,
    ) -> Result<InlineHook, HookError> {
        unsafe {
            InlineHook::install_with(target, referral_detour as *const u8, |trampoline| {
                ORIGINAL.set(trampoline as usize);
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    const REFERRAL_SAMPLE: [u8; 71] = [
        0x55, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x53, 0x49, 0x89, 0xd4, 0x49, 0x89,
        0xf6, 0x49, 0x89, 0xfd, 0x4c, 0x8b, 0x39, 0xff, 0x15, 0x00, 0x00, 0x00, 0x00, 0x49, 0x8b,
        0x36, 0x48, 0x83, 0xfe, 0x02, 0x49, 0x8b, 0x56, 0x08, 0x41, 0x0f, 0x11, 0x4d, 0x10, 0x41,
        0x0f, 0x11, 0x45, 0x00, 0x49, 0xc7, 0x45, 0x00, 0x00, 0x00, 0x00, 0x00, 0x4c, 0x89, 0xe8,
        0x5b, 0x41, 0x5c, 0x41, 0x5d, 0x41, 0x5e, 0x41, 0x5f, 0x5d, 0xc3,
    ];

    const HEADING_NEW_SAMPLE: [u8; 33] = [
        0x48, 0x89, 0xf8, 0x48, 0x8b, 0x4a, 0x10, 0x48, 0x89, 0x4f, 0x78, 0x0f, 0x10, 0x02, 0x0f,
        0x11, 0x47, 0x68, 0x66, 0x89, 0xb7, 0xb4, 0x00, 0x00, 0x00, 0xc7, 0x47, 0x40, 0x01, 0x00,
        0x00, 0x00, 0xc3,
    ];

    const STYLER_SAMPLE: [u8; 34] = [
        0x49, 0x89, 0xf6, 0x41, 0x8b, 0x46, 0x40, 0x48, 0x8d, 0x0d, 0x00, 0x10, 0x00, 0x00, 0x48,
        0x63, 0x04, 0x81, 0x48, 0x01, 0xc8, 0x48, 0x89, 0x5c, 0x24, 0x30, 0x44, 0x89, 0x64, 0x24,
        0x2c, 0xff, 0xe0, 0xc3,
    ];

    const FLEX_NONE_SAMPLE: [u8; 46] = [
        0x48, 0xc7, 0x80, 0xf0, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x48, 0xc7, 0x80, 0xf8,
        0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0xb9, 0xff, 0xff, 0xff, 0xff, 0x48, 0x89, 0x88,
        0x38, 0x02, 0x00, 0x00, 0xba, 0x88, 0x00, 0x00, 0x00, 0xff, 0x15, 0x00, 0x00, 0x00, 0x00,
        0xc3,
    ];

    #[test]
    fn formats_counts_with_commas_and_singular_member() {
        assert_eq!(format_number(0), "0");
        assert_eq!(format_number(999), "999");
        assert_eq!(format_number(1_000), "1,000");
        assert_eq!(format_number(5_432), "5,432");
        assert_eq!(format_number(1_234_567), "1,234,567");

        assert_eq!(
            format_counts(GuildCounts {
                online: Some(128),
                total: Some(5_432),
            }),
            Some("● 128 online  ○ 5,432 members".to_owned())
        );
        assert_eq!(
            format_counts(GuildCounts {
                online: Some(12),
                total: None,
            }),
            Some("● 12 online".to_owned())
        );
        assert_eq!(
            format_counts(GuildCounts {
                online: None,
                total: Some(1),
            }),
            Some("○ 1 member".to_owned())
        );
        assert_eq!(format_counts(GuildCounts::default()), None);
    }

    #[test]
    fn parses_control_answers_and_tracks_active_guild_changes() {
        let now = Instant::now();
        let mut state = CountsState::default();

        assert_eq!(parse_counts(&Value::Null), None);
        assert_eq!(parse_counts(&json!({})), None);
        assert_eq!(
            parse_counts(&json!({ "online": 12, "total": 50 })),
            Some(GuildCounts {
                online: Some(12),
                total: Some(50),
            })
        );

        let (initial, notify) = state.select_guild(10);

        assert_eq!(initial, None);
        assert!(notify);
        assert_eq!(state.due(true, now), Some(Due::calmly(now)));
        assert_eq!(
            state.take_question(now),
            Some(Request::Query {
                plugin: "member-counts".to_owned(),
                question: "counts 10".to_owned(),
            })
        );
        assert!(state.learn(&json!({ "online": 12, "total": 50 }), now));
        assert!(!state.learn(&json!({ "online": 12, "total": 50 }), now));
        assert!(state.learn(&json!({ "online": 13, "total": 50 }), now));

        let (cached, _) = state.select_guild(10);

        assert_eq!(
            cached,
            Some(GuildCounts {
                online: Some(13),
                total: Some(50),
            })
        );
        assert_eq!(
            state.due(true, now),
            Some(Due::calmly(now + DRAWN_PACE.fresh_for))
        );

        let _ = state.take_question(now + DRAWN_PACE.fresh_for);

        assert!(state.learn(&Value::Null, now + DRAWN_PACE.fresh_for));
        assert_eq!(state.due(true, now + DRAWN_PACE.fresh_for), None);
    }

    #[test]
    fn recognises_the_sysv_referral_builder_only_on_unix_and_rejects_near_misses() {
        let sysv = decode(&REFERRAL_SAMPLE, 0x1000);

        let mut wrong_tag = REFERRAL_SAMPLE;

        wrong_tag[34] = 3;

        let mut no_none_store = REFERRAL_SAMPLE;

        no_none_store[53] = 1;

        let mut wrong_return = REFERRAL_SAMPLE;

        wrong_return[59] = 0xf0;

        assert_eq!(is_referral_builder(&sysv), cfg!(unix));
        assert!(!is_referral_builder(&decode(&wrong_tag, 0x1000)));
        assert!(!is_referral_builder(&decode(&no_none_store, 0x1000)));
        assert!(!is_referral_builder(&decode(&wrong_return, 0x1000)));
    }

    #[test]
    fn recognises_heading_muted_colour_even_with_spills_before_jump() {
        let heading_new = decode(&HEADING_NEW_SAMPLE, 0x2000);
        let styler = decode(&STYLER_SAMPLE, 0x3000);
        let add_ad0 = decode(&[0x49, 0x81, 0xc5, 0xd0, 0x0a, 0x00, 0x00], 0x3100);
        let add_other = decode(&[0x49, 0x81, 0xc5, 0xb4, 0x0a, 0x00, 0x00], 0x3120);

        let found = muted_colour_in(&styler, &heading_new, 0xad0, |_, index| match index {
            0..=2 => Some(add_other.clone()),
            3 => Some(add_ad0.clone()),
            4 => Some(add_other.clone()),
            _ => None,
        });

        assert!(is_heading_new(&heading_new));
        assert_eq!(
            found,
            Some(MutedColour {
                field_offset: 0x40,
                tag: 3,
            })
        );

        let duplicate = muted_colour_in(&styler, &heading_new, 0xad0, |_, index| match index {
            1 | 3 => Some(add_ad0.clone()),
            0 | 2 => Some(add_other.clone()),
            _ => None,
        });

        assert_eq!(duplicate, None);

        let mut wrong_offset = HEADING_NEW_SAMPLE;

        wrong_offset[27] = 0x48;

        let mismatched = muted_colour_in(
            &styler,
            &decode(&wrong_offset, 0x2000),
            0xad0,
            |_, index| match index {
                3 => Some(add_ad0.clone()),
                _ => None,
            },
        );

        assert_eq!(mismatched, None);
    }

    #[test]
    fn recognises_div_flex_none_and_rejects_wrong_size() {
        let code = decode(&FLEX_NONE_SAMPLE, 0x4000);

        assert_eq!(is_flex_none(&code, 0x88), Some((0xf0, 0x238)));
        assert_eq!(is_flex_none(&code, 0x90), None);
    }
}
