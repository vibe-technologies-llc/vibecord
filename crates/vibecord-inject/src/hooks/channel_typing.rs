use std::{
    collections::HashSet,
    panic::catch_unwind,
    sync::OnceLock,
    time::{Duration, Instant},
};

use iced_x86::{Instruction, MemorySize, Mnemonic, OpKind, Register};
use parking_lot::Mutex;
use serde_json::Value;
use vibecord_control::{Request, Response, known::channel_typing};

use super::{
    asm::{
        WORD, behind_thunk, decode_at, general_register, is_slot_call, offset_from, only,
        slot_call_target, writes_its_first_operand,
    },
    control_feed::{Answer, Due, Pace, Schedule, Source, nudge, settle_owed_redraw},
    ffi::{Original, frame_entry, function},
    kits::{KitId, Kits},
    main_thread, plugin_switches,
    theme_colours::ThemeNames,
};
use crate::{
    hook::{HookError, InlineHook},
    image::{Located, MainImage},
    parts::Part,
    registry::{Found, Hook, Need},
};

const ACTIONS_LINE_ANCHOR: &[u8] = b"ch-actions-line";
const CHANNEL_ROW_ANCHOR: &[u8] = b"channel-row";
const ROW_ID_PREFIX: &[u8] = b"row";
const CH_ID_PREFIX: &[u8] = b"ch";
const TYPING_DOTS_ANCHOR: &[u8] = b"typing-dots";
const MUTED_TOKEN: &[u8] = b"text-muted";
const FALLBACK_MUTED_COLOUR: u32 = 0x949b_a4ff;
const TYPING_DOT_SIZE: f32 = 4.0;
const TYPING_DOT_OPACITY: f32 = 1.0;
const DOTS_LEFT_PADDING: f32 = 4.0;
const ONE_F32_BITS: u32 = 1.0_f32.to_bits();
const NEW_NODE_REACH: usize = 6;
const SETUP_REACH: usize = 8;
const PROLOGUE_SEARCH_LIMIT: usize = 32;
const FLEX_NONE_SEARCH_CALLS: usize = 4;
const FLEX_NONE_MAX_BYTES: usize = 0x100;
const PADDING_MAX_BYTES: usize = 0x80;
const PADDING_LEFT_DELTA: usize = 0x10;
const TYPING_DOTS_MAX_BYTES: usize = 0x200;
const THEME_READ_REACH: usize = 48;
const THEME_DEREF_MAX_BYTES: usize = 0x60;
const THEME_TAG_DIRECT: u64 = 0;
const THEME_TAG_ALT: u64 = 2;
const THEME_TAG_CHAIN: u64 = 3;
const DRAWN_KEPT: usize = 512;
const DRAWN_PACE: Pace = Pace {
    fresh_for: Duration::from_millis(250),
    retry_after: Duration::from_secs(1),
};
const WATCH_PACE: Pace = Pace {
    fresh_for: Duration::from_millis(500),
    retry_after: Duration::from_secs(1),
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LiveTheme {
    TaggedFrame {
        tag_slot: usize,
        ptr_slot: usize,
        tagged_two: usize,
        tagged_other: usize,
        field: usize,
    },
    DerefCall {
        ptr_slot: usize,
        deref: usize,
        field: usize,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UiScale {
    pub read: usize,
    pub key: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Kit {
    pub site: usize,
    pub original: usize,
    pub new_node: usize,
    pub append: usize,
    pub typing_dots: usize,
    pub flex_none: Option<usize>,
    pub padding_left: Option<usize>,
    pub ui_scale: Option<UiScale>,
    pub theme: Option<LiveTheme>,
}

type SetRowIdFn = extern "C-unwind" fn(u64, *const u8, usize, u64) -> u64;
type NewNodeFn = extern "C-unwind" fn() -> u64;
type AppendFn = extern "C-unwind" fn(u64, u64) -> u64;
type StyleFn = extern "C-unwind" fn(u64) -> u64;
type PaddingFn = extern "C-unwind" fn(u64, f32) -> u64;
type ScaleFn = extern "C-unwind" fn(*const u8) -> f32;
type TypingDotsFn = extern "C-unwind" fn(u64, u32, f32, f32) -> u64;
type ThemeDerefFn = extern "C-unwind" fn(*const u8) -> *const u8;

static KIT: OnceLock<Kit> = OnceLock::new();
static ORIGINAL: Original<SetRowIdFn> = Original::new();
static STATE: Mutex<Option<TypingState>> = Mutex::new(None);
static TYPING_SOURCE: TypingSource = TypingSource;

#[derive(Default)]
struct TypingState {
    enabled: bool,
    typing: HashSet<u64>,
    drawn: HashSet<u64>,
    schedule: Schedule,
}

struct TypingSource;

impl TypingState {
    fn observe_draw(&mut self, channel: u64) -> (bool, bool) {
        let was_disabled = !self.enabled;

        self.enabled = true;

        if self.drawn.len() >= DRAWN_KEPT && !self.drawn.contains(&channel) {
            self.drawn.clear();
        }

        self.drawn.insert(channel);

        let typing = self.typing.contains(&channel);
        let newly_wanted = self.schedule.want();

        (typing, was_disabled || newly_wanted)
    }

    fn disable(&mut self) {
        self.enabled = false;
        self.typing.clear();
        self.drawn.clear();
    }

    fn due(&self, can_redraw: bool, now: Instant) -> Option<Due> {
        if !self.enabled || self.schedule.is_asking() {
            return None;
        }

        let watched = (can_redraw && (!self.drawn.is_empty() || !self.typing.is_empty()))
            .then(|| self.schedule.rests_until(WATCH_PACE).unwrap_or(now));

        self.schedule
            .due_at(DRAWN_PACE, now)
            .into_iter()
            .chain(watched)
            .min()
            .map(Due::calmly)
    }

    fn take_question(&mut self, now: Instant) -> Option<Request> {
        if !self.enabled {
            return None;
        }

        self.schedule.begin(now);

        Some(Request::Query {
            plugin: channel_typing::ID.to_owned(),
            question: channel_typing::TYPING.to_owned(),
        })
    }

    fn learn(&mut self, answer: &Value, now: Instant) -> Option<bool> {
        self.schedule.answered(now);

        if answer.is_null() {
            let had_typing = !self.typing.is_empty();

            self.disable();

            return Some(had_typing);
        }

        let parsed = parse_channels(answer)?;
        let changed = self.typing != parsed;

        self.typing = parsed;

        Some(changed)
    }
}

impl Source for TypingSource {
    fn name(&self) -> &'static str {
        "channel typing"
    }

    fn due(&self, now: Instant) -> Option<Due> {
        STATE.lock().as_ref()?.due(main_thread::available(), now)
    }

    fn question(&self, now: Instant) -> Option<Request> {
        STATE
            .lock()
            .get_or_insert_with(TypingState::default)
            .take_question(now)
    }

    fn answered(&self, now: Instant, response: Response) -> Answer {
        let Response::Answer { answer } = response else {
            return Answer::NotUnderstood;
        };

        match STATE
            .lock()
            .get_or_insert_with(TypingState::default)
            .learn(&answer, now)
        {
            Some(true) => Answer::Changed,
            Some(false) => Answer::Unchanged,
            None => Answer::NotUnderstood,
        }
    }

    fn failed(&self, now: Instant) -> bool {
        STATE
            .lock()
            .get_or_insert_with(TypingState::default)
            .schedule
            .failed(now)
    }
}

pub fn parse_channels(answer: &Value) -> Option<HashSet<u64>> {
    answer
        .get("channels")?
        .as_array()?
        .iter()
        .map(Value::as_u64)
        .collect()
}

fn is_channel_typing(channel: u64) -> bool {
    settle_owed_redraw();

    let (typing, notify) = {
        let mut state = STATE.lock();

        state
            .get_or_insert_with(TypingState::default)
            .observe_draw(channel)
    };

    if notify {
        nudge(&TYPING_SOURCE);
    }

    typing
}

fn disable_watching() {
    let mut state = STATE.lock();

    if let Some(state) = state.as_mut()
        && state.enabled
    {
        state.disable();
    }
}

fn is_immediate(kind: OpKind) -> bool {
    matches!(
        kind,
        OpKind::Immediate8
            | OpKind::Immediate16
            | OpKind::Immediate32
            | OpKind::Immediate8to32
            | OpKind::Immediate8to64
            | OpKind::Immediate32to64
    )
}

fn writes_register(instruction: &Instruction, register: Register) -> bool {
    instruction.op_count() > 0
        && instruction.op0_kind() == OpKind::Register
        && writes_its_first_operand(instruction)
        && general_register(instruction.op0_register()).map(|(full, _)| full)
            == general_register(register).map(|(full, _)| full)
}

fn moves_stack(instruction: &Instruction) -> bool {
    matches!(
        instruction.mnemonic(),
        Mnemonic::Push | Mnemonic::Pop | Mnemonic::Ret
    ) || (matches!(instruction.mnemonic(), Mnemonic::Add | Mnemonic::Sub)
        && instruction.op0_kind() == OpKind::Register
        && instruction.op0_register() == Register::RSP)
}

fn lea_matches(image: &MainImage, instruction: &Instruction, text: &[u8]) -> bool {
    instruction.mnemonic() == Mnemonic::Lea
        && instruction.is_ip_rel_memory_operand()
        && image.readable(instruction.ip_rel_memory_address() as usize, text.len()) == Some(text)
}

fn keyed_id_call_at(
    image: &MainImage,
    code: &[Instruction],
    call_at: usize,
    prefix: &[u8],
) -> Option<usize> {
    if !is_slot_call(&code[call_at]) {
        return None;
    }

    let mut saw_prefix = false;
    let mut saw_len = false;
    let mut slot = None;

    for instruction in code[call_at.saturating_sub(SETUP_REACH)..call_at]
        .iter()
        .rev()
    {
        if instruction.mnemonic() == Mnemonic::Call {
            break;
        }

        if !saw_prefix && writes_register(instruction, Register::RSI) {
            if !lea_matches(image, instruction, prefix) {
                return None;
            }

            saw_prefix = true;
        }

        if !saw_len && writes_register(instruction, Register::RDX) {
            if instruction.mnemonic() != Mnemonic::Mov
                || !is_immediate(instruction.op1_kind())
                || instruction.immediate(1) != prefix.len() as u64
            {
                return None;
            }

            saw_len = true;
        }

        if slot.is_none() && writes_register(instruction, Register::RCX) {
            if instruction.mnemonic() != Mnemonic::Mov || instruction.op1_kind() != OpKind::Memory {
                return None;
            }

            slot = offset_from(instruction, Register::RSP);
        }
    }

    (saw_prefix && saw_len).then_some(slot?)
}

pub fn stores_props_field_to_slot(code: &[Instruction], slot: usize) -> bool {
    let limit = code
        .iter()
        .position(|instruction| instruction.mnemonic() == Mnemonic::Call)
        .unwrap_or(code.len())
        .min(PROLOGUE_SEARCH_LIMIT);

    let mut props_regs = vec![Register::RDI];
    let mut loaded_from_props = Vec::new();

    for instruction in &code[..limit] {
        if instruction.mnemonic() == Mnemonic::Mov
            && instruction.op0_kind() == OpKind::Register
            && instruction.op1_kind() == OpKind::Register
            && props_regs.contains(&instruction.op1_register())
        {
            props_regs.push(instruction.op0_register());
        }

        if instruction.mnemonic() == Mnemonic::Mov
            && instruction.op0_kind() == OpKind::Register
            && instruction.op1_kind() == OpKind::Memory
            && props_regs.contains(&instruction.memory_base())
            && instruction.memory_index() == Register::None
            && instruction.memory_size() == MemorySize::UInt64
        {
            loaded_from_props.push(instruction.op0_register());
        }

        if instruction.mnemonic() == Mnemonic::Mov
            && instruction.op0_kind() == OpKind::Memory
            && offset_from(instruction, Register::RSP) == Some(slot)
            && instruction.op1_kind() == OpKind::Register
            && loaded_from_props.contains(&instruction.op1_register())
        {
            return true;
        }
    }

    false
}

fn find_new_node(image: &MainImage, code: &[Instruction], actions_lea: usize) -> Option<usize> {
    code[actions_lea.saturating_sub(NEW_NODE_REACH)..actions_lea]
        .iter()
        .rev()
        .find(|instruction| is_slot_call(instruction))
        .and_then(|call| slot_call_target(image, call))
}

fn find_append(
    image: &MainImage,
    code: &[Instruction],
    actions_lea: usize,
    row_id_at: usize,
) -> Option<usize> {
    let slice = &code[actions_lea..row_id_at];
    let jump_offset = slice.iter().position(|instruction| {
        instruction.mnemonic() == Mnemonic::Jmp && instruction.op0_kind() == OpKind::NearBranch64
    })?;

    let jump_target = slice[jump_offset].near_branch_target() as usize;

    let before_jump = slice[..jump_offset]
        .iter()
        .rev()
        .find(|instruction| is_slot_call(instruction))
        .and_then(|call| slot_call_target(image, call))?;

    let target_at = code
        .iter()
        .position(|instruction| instruction.ip() as usize == jump_target)?;
    let at_merge = code[target_at..row_id_at]
        .iter()
        .find(|instruction| is_slot_call(instruction))
        .and_then(|call| slot_call_target(image, call))?;

    (behind_thunk(image, before_jump) == behind_thunk(image, at_merge)).then_some(before_jump)
}

pub fn is_node_flex_none(code: &[Instruction]) -> bool {
    let Some(ret_at) = code
        .iter()
        .position(|instruction| instruction.mnemonic() == Mnemonic::Ret)
    else {
        return false;
    };
    let body = &code[..ret_at];

    let mut ones = Vec::new();
    let mut has_auto_basis = false;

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
            && offset_from(next, Register::RAX).is_some()
            && next.op1_kind() == OpKind::Register
            && next.op1_register() == Register::RCX
        {
            has_auto_basis = true;
        }
    }

    matches!(ones[..], [grow, shrink] if shrink == grow + WORD && has_auto_basis)
}

fn find_flex_none(
    image: &MainImage,
    code: &[Instruction],
    actions_lea: usize,
    row_id_at: usize,
) -> Option<usize> {
    code[actions_lea..row_id_at]
        .iter()
        .filter(|instruction| is_slot_call(instruction))
        .take(FLEX_NONE_SEARCH_CALLS)
        .filter_map(|call| slot_call_target(image, call))
        .find(|&target| {
            let body = decode_at(image, target, FLEX_NONE_MAX_BYTES);

            is_node_flex_none(&body)
        })
}

pub fn pixel_length_setter_field(code: &[Instruction]) -> Option<usize> {
    let ret_at = code
        .iter()
        .position(|instruction| instruction.mnemonic() == Mnemonic::Ret)?;
    let body = &code[..ret_at];

    let saves_xmm0 = body.iter().any(|instruction| {
        instruction.mnemonic() == Mnemonic::Movss
            && instruction.op0_kind() == OpKind::Memory
            && instruction.op1_kind() == OpKind::Register
            && instruction.op1_register() == Register::XMM0
    });

    if !saves_xmm0 {
        return None;
    }

    let mut fields = Vec::new();

    for (at, instruction) in body.iter().enumerate() {
        if instruction.mnemonic() == Mnemonic::Shl
            && instruction.op0_kind() == OpKind::Register
            && is_immediate(instruction.op1_kind())
            && instruction.immediate(1) == 0x20
        {
            let shifted = instruction.op0_register();

            for next in body[at + 1..].iter().take(3) {
                if next.mnemonic() == Mnemonic::Mov
                    && next.op0_kind() == OpKind::Memory
                    && next.op1_kind() == OpKind::Register
                    && next.op1_register() == shifted
                    && let Some(offset) = offset_from(next, Register::RAX)
                {
                    fields.push(offset);
                }
            }
        }
    }

    match fields[..] {
        [only] => Some(only),
        _ => None,
    }
}

fn find_padding_left_and_scale(
    image: &MainImage,
    code: &[Instruction],
    channel_row_lea: usize,
    actions_lea: usize,
) -> (Option<usize>, Option<UiScale>) {
    let pad_right_call = code[channel_row_lea..actions_lea]
        .iter()
        .enumerate()
        .find_map(|(offset, instruction)| {
            let target = slot_call_target(image, instruction)?;
            let body = decode_at(image, target, PADDING_MAX_BYTES);
            let field = pixel_length_setter_field(&body)?;

            Some((channel_row_lea + offset, field))
        });

    let Some((pad_right_at, pad_right_field)) = pad_right_call else {
        return (None, None);
    };

    let ui_scale = code[pad_right_at.saturating_sub(12)..pad_right_at]
        .windows(2)
        .find_map(|pair| {
            let [lea, call] = pair else {
                return None;
            };

            let loads_key = lea.mnemonic() == Mnemonic::Lea
                && lea.op0_kind() == OpKind::Register
                && lea.op0_register() == Register::RDI
                && lea.is_ip_rel_memory_operand();

            if !loads_key {
                return None;
            }

            let read = slot_call_target(image, call)?;

            Some(UiScale {
                read,
                key: lea.ip_rel_memory_address() as usize,
            })
        });

    let wanted = pad_right_field + PADDING_LEFT_DELTA;
    let mut left_candidates: Vec<usize> = code
        .iter()
        .filter(|instruction| is_slot_call(instruction))
        .filter_map(|call| slot_call_target(image, call))
        .filter(|&target| {
            let body = decode_at(image, target, PADDING_MAX_BYTES);

            pixel_length_setter_field(&body) == Some(wanted)
        })
        .collect();

    left_candidates.sort_unstable();
    left_candidates.dedup();

    let padding_left = match left_candidates[..] {
        [only] => Some(only),
        _ => None,
    };

    (padding_left, ui_scale)
}

pub fn is_typing_dots_builder(
    code: &[Instruction],
    slot_target: impl Fn(&Instruction) -> Option<usize>,
    read_f32_bits: impl Fn(usize) -> Option<u32>,
    lea_is_typing_dots: impl Fn(&Instruction) -> bool,
    new_node_core: usize,
) -> bool {
    let Some(first_call_at) = code
        .iter()
        .position(|instruction| instruction.mnemonic() == Mnemonic::Call)
    else {
        return false;
    };

    if slot_target(&code[first_call_at]) != Some(new_node_core) {
        return false;
    }

    let before = &code[..first_call_at];
    let saves_xmm0 = before.iter().any(|instruction| {
        instruction.mnemonic() == Mnemonic::Movss
            && instruction.op1_kind() == OpKind::Register
            && instruction.op1_register() == Register::XMM0
    });
    let saves_xmm1 = before.iter().any(|instruction| {
        instruction.mnemonic() == Mnemonic::Movss
            && instruction.op1_kind() == OpKind::Register
            && instruction.op1_register() == Register::XMM1
    });
    let saves_esi = before.iter().any(|instruction| {
        instruction.mnemonic() == Mnemonic::Mov
            && instruction.op1_kind() == OpKind::Register
            && general_register(instruction.op1_register()).map(|(full, _)| full)
                == Some(Register::RSI)
    });
    let saves_rdi = before.iter().any(|instruction| {
        instruction.mnemonic() == Mnemonic::Mov
            && instruction.op1_kind() == OpKind::Register
            && instruction.op1_register() == Register::RDI
    });

    if !(saves_xmm0 && saves_xmm1 && saves_esi && saves_rdi) {
        return false;
    }

    let has_maxss = code
        .iter()
        .any(|instruction| instruction.mnemonic() == Mnemonic::Maxss);
    let has_minss = code
        .iter()
        .any(|instruction| instruction.mnemonic() == Mnemonic::Minss);
    let loads_one = code.iter().any(|instruction| {
        instruction.mnemonic() == Mnemonic::Movss
            && instruction.is_ip_rel_memory_operand()
            && read_f32_bits(instruction.ip_rel_memory_address() as usize) == Some(ONE_F32_BITS)
    });
    let loads_label = code.iter().any(|instruction| {
        writes_register(instruction, Register::RSI) && lea_is_typing_dots(instruction)
    });
    let loads_len = code.iter().any(|instruction| {
        instruction.mnemonic() == Mnemonic::Mov
            && writes_register(instruction, Register::RDX)
            && is_immediate(instruction.op1_kind())
            && instruction.immediate(1) == TYPING_DOTS_ANCHOR.len() as u64
    });

    has_maxss && has_minss && loads_one && loads_label && loads_len
}

fn resolve_typing_dots(image: &MainImage, new_node: usize) -> Option<usize> {
    let new_node_core = behind_thunk(image, new_node);
    let anchors = image.find_data(TYPING_DOTS_ANCHOR);
    let sites = image.lea_references(&anchors);

    let mut matches: Vec<usize> = image
        .functions_holding(&sites)
        .into_iter()
        .filter(|function| function.len() <= TYPING_DOTS_MAX_BYTES)
        .filter(|function| {
            let Some(code) = image.function_code(function.start) else {
                return false;
            };

            is_typing_dots_builder(
                &code,
                |instruction| Some(behind_thunk(image, slot_call_target(image, instruction)?)),
                |address| {
                    let bytes = image.readable(address, size_of::<u32>())?;

                    Some(u32::from_le_bytes(bytes.try_into().ok()?))
                },
                |instruction| lea_matches(image, instruction, TYPING_DOTS_ANCHOR),
                new_node_core,
            )
        })
        .map(|function| function.start)
        .collect();

    matches.sort_unstable();
    matches.dedup();

    match matches[..] {
        [only] => Some(only),
        _ => None,
    }
}

pub fn is_theme_deref(code: &[Instruction]) -> bool {
    let has_call = code
        .iter()
        .any(|instruction| instruction.mnemonic() == Mnemonic::Call);
    let has_ret = code
        .iter()
        .any(|instruction| instruction.mnemonic() == Mnemonic::Ret);

    if has_call || !has_ret {
        return false;
    }

    let compares_chain = code.iter().any(|instruction| {
        instruction.mnemonic() == Mnemonic::Cmp
            && instruction.op0_kind() == OpKind::Register
            && is_immediate(instruction.op1_kind())
            && instruction.immediate(1) == THEME_TAG_CHAIN
    });
    let adds_10 = code.iter().any(|instruction| {
        instruction.mnemonic() == Mnemonic::Add
            && instruction.op0_kind() == OpKind::Register
            && instruction.op0_register() == Register::RAX
            && is_immediate(instruction.op1_kind())
            && instruction.immediate(1) == 0x10
    });
    let adds_70 = code.iter().any(|instruction| {
        instruction.mnemonic() == Mnemonic::Add
            && instruction.op0_kind() == OpKind::Register
            && instruction.op0_register() == Register::RAX
            && is_immediate(instruction.op1_kind())
            && instruction.immediate(1) == 0x70
    });

    compares_chain && adds_10 && adds_70
}

pub fn live_theme_after(
    code: &[Instruction],
    slot_target: impl Fn(&Instruction) -> Option<usize>,
    is_deref_fn: impl Fn(usize) -> bool,
    field: usize,
) -> Option<LiveTheme> {
    let mut window = Vec::new();

    for instruction in code.iter().take(THEME_READ_REACH) {
        if moves_stack(instruction) {
            break;
        }

        window.push(*instruction);
    }

    for (at, instruction) in window.iter().enumerate() {
        if is_slot_call(instruction)
            && let Some(target) = slot_target(instruction)
            && is_deref_fn(target)
            && let Some(load) = window[at.saturating_sub(4)..at]
                .iter()
                .rev()
                .find(|before| writes_register(before, Register::RDI))
            && load.mnemonic() == Mnemonic::Mov
            && load.op1_kind() == OpKind::Memory
            && let Some(ptr_slot) = offset_from(load, Register::RSP)
        {
            return Some(LiveTheme::DerefCall {
                ptr_slot,
                deref: target,
                field,
            });
        }
    }

    let mut tag_slot = None;
    let mut ptr_slot = None;
    let mut saw_cmp_two = false;
    let mut adds = Vec::new();

    for instruction in &window {
        if instruction.mnemonic() == Mnemonic::Mov
            && instruction.op0_kind() == OpKind::Register
            && instruction.op1_kind() == OpKind::Memory
            && let Some(slot) = offset_from(instruction, Register::RSP)
        {
            match instruction.op0_register() {
                Register::RCX if tag_slot.is_none() => tag_slot = Some(slot),
                Register::RAX if ptr_slot.is_none() => ptr_slot = Some(slot),
                _ => {}
            }
        }

        if instruction.mnemonic() == Mnemonic::Cmp
            && instruction.op0_kind() == OpKind::Register
            && general_register(instruction.op0_register()).map(|(full, _)| full)
                == Some(Register::RCX)
            && is_immediate(instruction.op1_kind())
            && instruction.immediate(1) == THEME_TAG_ALT
        {
            saw_cmp_two = true;
        }

        if saw_cmp_two
            && instruction.mnemonic() == Mnemonic::Add
            && instruction.op0_kind() == OpKind::Register
            && instruction.op0_register() == Register::RAX
            && is_immediate(instruction.op1_kind())
        {
            let value = instruction.immediate(1) as usize;

            if matches!(value, 0x10 | 0x70) && !adds.contains(&value) {
                adds.push(value);
            }
        }
    }

    if let (Some(tag_slot), Some(ptr_slot), true) = (tag_slot, ptr_slot, saw_cmp_two)
        && adds.contains(&0x10)
        && adds.contains(&0x70)
    {
        return Some(LiveTheme::TaggedFrame {
            tag_slot,
            ptr_slot,
            tagged_two: 0x10,
            tagged_other: 0x70,
            field,
        });
    }

    None
}

fn resolve_live_theme(
    image: &MainImage,
    code: &[Instruction],
    row_id_at: usize,
    theme_names: Option<&ThemeNames>,
) -> Option<LiveTheme> {
    let field = theme_names?.field_of(MUTED_TOKEN)?;

    live_theme_after(
        &code[row_id_at + 1..],
        |instruction| slot_call_target(image, instruction),
        |target| {
            let range = image.function_at(target);

            range.is_some_and(|range| range.len() <= THEME_DEREF_MAX_BYTES)
                && image
                    .function_code(target)
                    .is_some_and(|body| is_theme_deref(&body))
        },
        field,
    )
}

pub fn resolve(image: &MainImage, theme_names: Option<&ThemeNames>) -> Option<Kit> {
    let anchors = image.find_data(ACTIONS_LINE_ANCHOR);
    let sites = image.lea_references(&anchors);
    let function = only(image.functions_holding(&sites)).part("channel row builder")?;
    let code = image
        .function_code(function.start)
        .part("channel row builder code")?;

    let channel_row_lea = code
        .iter()
        .position(|instruction| lea_matches(image, instruction, CHANNEL_ROW_ANCHOR))
        .part("channel-row anchor")?;
    let actions_lea = only(
        code.iter()
            .enumerate()
            .filter(|(_, instruction)| lea_matches(image, instruction, ACTIONS_LINE_ANCHOR))
            .map(|(at, _)| at),
    )
    .part("ch-actions-line anchor")?;

    if channel_row_lea >= actions_lea {
        return None.part("channel-row before ch-actions-line");
    }

    let (row_id_at, channel_id_slot) = only(
        (actions_lea..code.len())
            .filter_map(|at| Some((at, keyed_id_call_at(image, &code, at, ROW_ID_PREFIX)?))),
    )
    .part("channel row keyed-id call")?;

    if !stores_props_field_to_slot(&code, channel_id_slot) {
        return None.part("channel id from props");
    }

    let ch_id_matches = (0..actions_lea)
        .any(|at| keyed_id_call_at(image, &code, at, CH_ID_PREFIX) == Some(channel_id_slot));

    if !ch_id_matches {
        return None.part("channel pill keyed-id matches row channel id");
    }

    let site = code[row_id_at].ip() as usize;
    let original = slot_call_target(image, &code[row_id_at]).part("channel row keyed-id callee")?;
    let new_node = find_new_node(image, &code, actions_lea).part("retained node new")?;
    let append = find_append(image, &code, actions_lea, row_id_at).part("retained node append")?;
    let typing_dots = resolve_typing_dots(image, new_node).part("retained typing-dots builder")?;

    let flex_none = find_flex_none(image, &code, actions_lea, row_id_at).part("retained flex_none");
    let (padding_left, ui_scale) =
        find_padding_left_and_scale(image, &code, channel_row_lea, actions_lea);
    let padding_left = padding_left.part("retained padding_left");
    let ui_scale = ui_scale.part("channel row ui scale");
    let theme = resolve_live_theme(image, &code, row_id_at, theme_names).part("channel row theme");

    Some(Kit {
        site,
        original,
        new_node,
        append,
        typing_dots,
        flex_none,
        padding_left,
        ui_scale,
        theme,
    })
}

pub fn publish(kit: Kit) {
    let _ = KIT.set(kit);
}

unsafe fn live_muted_colour(theme: Option<LiveTheme>, frame: *const u8) -> u32 {
    if frame.is_null() {
        return FALLBACK_MUTED_COLOUR;
    }

    let Some(theme) = theme else {
        return FALLBACK_MUTED_COLOUR;
    };

    match theme {
        LiveTheme::TaggedFrame {
            tag_slot,
            ptr_slot,
            tagged_two,
            tagged_other,
            field,
        } => {
            let tag = unsafe { frame.add(tag_slot).cast::<u64>().read_unaligned() };
            let ptr = unsafe { frame.add(ptr_slot).cast::<*const u8>().read_unaligned() };

            if ptr.is_null() {
                return FALLBACK_MUTED_COLOUR;
            }

            let base = match tag {
                THEME_TAG_DIRECT => ptr,
                THEME_TAG_ALT => unsafe { ptr.add(tagged_two) },
                _ => unsafe { ptr.add(tagged_other) },
            };

            unsafe { base.add(field).cast::<u32>().read_unaligned() }
        }

        LiveTheme::DerefCall {
            ptr_slot,
            deref,
            field,
        } => {
            let field_ptr = unsafe { frame.add(ptr_slot).cast::<*const u8>().read_unaligned() };

            if field_ptr.is_null() {
                return FALLBACK_MUTED_COLOUR;
            }

            let base = function::<ThemeDerefFn>(deref)(field_ptr);

            if base.is_null() {
                return FALLBACK_MUTED_COLOUR;
            }

            unsafe { base.add(field).cast::<u32>().read_unaligned() }
        }
    }
}

fn current_scale(scale: Option<UiScale>) -> f32 {
    let Some(scale) = scale else {
        return 1.0;
    };
    let value = function::<ScaleFn>(scale.read)(scale.key as *const u8);

    if value.is_finite() && value > 0.0 {
        value
    } else {
        1.0
    }
}

fn append_typing_dots(kit: Kit, row_node: u64, channel_id: u64, frame: *const u8) -> u64 {
    let colour = unsafe { live_muted_colour(kit.theme, frame) };
    let dots = function::<TypingDotsFn>(kit.typing_dots)(
        channel_id,
        colour,
        TYPING_DOT_SIZE,
        TYPING_DOT_OPACITY,
    );

    let mark = if let (Some(flex_none), Some(padding_left)) = (kit.flex_none, kit.padding_left) {
        let padding = DOTS_LEFT_PADDING * current_scale(kit.ui_scale);
        let wrapper = function::<NewNodeFn>(kit.new_node)();
        let wrapper = function::<StyleFn>(flex_none)(wrapper);

        let wrapper = function::<PaddingFn>(padding_left)(wrapper, padding);

        function::<AppendFn>(kit.append)(wrapper, dots)
    } else {
        dots
    };

    function::<AppendFn>(kit.append)(row_node, mark)
}

frame_entry!(row_id_entry, [], r8, row_id_detour);

extern "C-unwind" fn row_id_detour(
    row_node: u64,
    id_ptr: *const u8,
    id_len: usize,
    channel_id: u64,
    frame: *const u8,
) -> u64 {
    let node = ORIGINAL.get()(row_node, id_ptr, id_len, channel_id);

    catch_unwind(|| {
        if !plugin_switches::is_on(channel_typing::ID) {
            disable_watching();

            return node;
        }

        if channel_id == 0 {
            return node;
        }

        let Some(kit) = KIT.get().copied() else {
            return node;
        };

        if !is_channel_typing(channel_id) {
            return node;
        }

        append_typing_dots(kit, node, channel_id, frame)
    })
    .unwrap_or(node)
}

pub struct ChannelTyping;

impl Hook for ChannelTyping {
    fn id(&self) -> &'static str {
        "channel-typing"
    }

    fn summary(&self) -> &'static str {
        "draws typing dots on server channel rows where someone is typing (Channel Typing)"
    }

    fn requires(&self) -> &'static [Need] {
        &[Need::Kit(KitId::ChannelTyping)]
    }

    fn locate(&self, _image: &MainImage, kits: &Kits, _found: &mut Found) -> Located {
        kits.channel_typing
            .map_or(Located::NotFound, |kit| Located::At(kit.site))
    }

    unsafe fn install(
        &self,
        target: *mut u8,
        kits: &Kits,
        _found: &Found,
    ) -> Result<InlineHook, HookError> {
        let kit = kits
            .channel_typing
            .expect("channel-typing requires KitId::ChannelTyping");

        ORIGINAL.set(kit.original);

        unsafe { InlineHook::redirect_call(target, row_id_entry as *const u8) }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::hooks::asm::decode;

    const FLEX_NONE_NODE: [u8; 45] = [
        0x48, 0xc7, 0x80, 0xf0, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x48, 0xc7, 0x80, 0xf8,
        0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0xb9, 0xff, 0xff, 0xff, 0xff, 0x48, 0x89, 0x88,
        0x38, 0x02, 0x00, 0x00, 0x48, 0x8b, 0x44, 0x24, 0x08, 0x48, 0x83, 0xc4, 0x10, 0x5b, 0xc3,
    ];

    const PADDING_LEFT_NODE: [u8; 28] = [
        0xf3, 0x0f, 0x11, 0x44, 0x24, 0x04, 0x66, 0x0f, 0x6e, 0x44, 0x24, 0x04, 0x66, 0x0f, 0x7e,
        0xc1, 0x48, 0xc1, 0xe1, 0x20, 0x48, 0x89, 0x88, 0xb0, 0x01, 0x00, 0x00, 0xc3,
    ];

    const THEME_DEREF_SAMPLE: [u8; 53] = [
        0x48, 0x89, 0xf8, 0x48, 0x8b, 0x08, 0x48, 0x8b, 0x40, 0x08, 0x48, 0x83, 0xf9, 0x03, 0x75,
        0x11, 0x48, 0x83, 0xc0, 0x10, 0x48, 0x8b, 0x08, 0x48, 0x8b, 0x40, 0x08, 0x48, 0x83, 0xf9,
        0x03, 0x74, 0xef, 0x48, 0x85, 0xc9, 0x74, 0x0e, 0x83, 0xf9, 0x01, 0x75, 0x05, 0x48, 0x83,
        0xc0, 0x70, 0xc3, 0x48, 0x83, 0xc0, 0x10, 0xc3,
    ];

    const PROPS_PROLOGUE: [u8; 19] = [
        0x49, 0x89, 0xfe, 0x48, 0x8b, 0x87, 0xd8, 0x00, 0x00, 0x00, 0x48, 0x89, 0x44, 0x24, 0x38,
        0xe8, 0x00, 0x00, 0x00,
    ];

    const TAGGED_THEME_AFTER: [u8; 31] = [
        0x48, 0x8b, 0x4c, 0x24, 0x28, 0x48, 0x8b, 0x44, 0x24, 0x10, 0x48, 0x85, 0xc9, 0x74, 0x0c,
        0x83, 0xf9, 0x02, 0x75, 0x06, 0x48, 0x83, 0xc0, 0x10, 0xeb, 0x04, 0x48, 0x83, 0xc0, 0x70,
        0x90,
    ];

    const DEREF_THEME_AFTER: [u8; 11] = [
        0x48, 0x8b, 0x7c, 0x24, 0x08, 0xff, 0x15, 0x10, 0x00, 0x00, 0x00,
    ];

    #[test]
    fn parses_control_answers_and_refreshes_only_when_typing_set_changes() {
        let now = Instant::now();
        let mut state = TypingState::default();

        assert_eq!(state.due(true, now), None);
        assert_eq!(state.take_question(now), None);

        let (typing, notify) = state.observe_draw(100);

        assert!(!typing);
        assert!(notify);
        assert_eq!(state.due(true, now), Some(Due::calmly(now)));
        assert_eq!(
            state.take_question(now),
            Some(Request::Query {
                plugin: "channel-typing".to_owned(),
                question: "typing".to_owned(),
            })
        );
        assert_eq!(state.due(true, now), None);
        assert_eq!(state.learn(&json!({ "channels": [100] }), now), Some(true));

        let (typing, _) = state.observe_draw(100);

        assert!(typing);
        assert_eq!(
            state.due(true, now),
            Some(Due::calmly(now + DRAWN_PACE.fresh_for))
        );

        let later = now + WATCH_PACE.fresh_for;

        assert!(state.take_question(later).is_some());
        assert_eq!(
            state.learn(&json!({ "channels": [100] }), later),
            Some(false)
        );
        assert_eq!(
            state.due(true, later),
            Some(Due::calmly(later + WATCH_PACE.fresh_for))
        );

        let expired = later + Duration::from_secs(10);

        assert!(state.take_question(expired).is_some());
        assert_eq!(state.learn(&json!({ "channels": [] }), expired), Some(true));
        assert_eq!(
            state.due(true, expired),
            Some(Due::calmly(expired + WATCH_PACE.fresh_for))
        );
    }

    #[test]
    fn null_answer_stops_watching_and_only_refreshes_if_marks_were_shown() {
        let now = Instant::now();
        let mut state = TypingState::default();

        let _ = state.observe_draw(100);
        let _ = state.take_question(now);

        assert_eq!(state.learn(&json!({ "channels": [100] }), now), Some(true));

        let _ = state.take_question(now + WATCH_PACE.fresh_for);

        assert_eq!(
            state.learn(&Value::Null, now + WATCH_PACE.fresh_for),
            Some(true)
        );
        assert_eq!(state.due(true, now + WATCH_PACE.fresh_for), None);
        assert_eq!(state.take_question(now + WATCH_PACE.fresh_for), None);

        let _ = state.observe_draw(100);
        let _ = state.take_question(now + Duration::from_secs(2));

        assert_eq!(
            state.learn(&Value::Null, now + Duration::from_secs(2)),
            Some(false)
        );
        assert_eq!(state.due(true, now + Duration::from_secs(2)), None);
    }

    #[test]
    fn recognises_node_style_helpers_props_slot_and_theme_shapes() {
        assert!(is_node_flex_none(&decode(&FLEX_NONE_NODE, 0x1000)));
        assert_eq!(
            pixel_length_setter_field(&decode(&PADDING_LEFT_NODE, 0x2000)),
            Some(0x1b0)
        );
        assert!(is_theme_deref(&decode(&THEME_DEREF_SAMPLE, 0x3000)));
        assert!(stores_props_field_to_slot(
            &decode(&PROPS_PROLOGUE, 0x4000),
            0x38
        ));
        assert!(!stores_props_field_to_slot(
            &decode(&PROPS_PROLOGUE, 0x4000),
            0x40
        ));
        assert_eq!(
            live_theme_after(
                &decode(&TAGGED_THEME_AFTER, 0x5000),
                |_| None,
                |_| false,
                0xad0
            ),
            Some(LiveTheme::TaggedFrame {
                tag_slot: 0x28,
                ptr_slot: 0x10,
                tagged_two: 0x10,
                tagged_other: 0x70,
                field: 0xad0,
            })
        );
        assert_eq!(
            live_theme_after(
                &decode(&DEREF_THEME_AFTER, 0x6000),
                |_| Some(0x7000),
                |target| target == 0x7000,
                0xad0
            ),
            Some(LiveTheme::DerefCall {
                ptr_slot: 0x08,
                deref: 0x7000,
                field: 0xad0,
            })
        );
    }
}
