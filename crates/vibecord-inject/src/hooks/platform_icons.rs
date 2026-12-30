use std::{
    panic::{AssertUnwindSafe, catch_unwind},
    sync::OnceLock,
};

use iced_x86::{Instruction, Mnemonic, OpKind, Register};
use tracing::debug;

use super::{
    asm::{
        GPRS, behind_thunk, decode, decode_up_to, gpr, is_stack_read, read_word, slot_call,
        until_return,
    },
    ffi::{frame_entry, function},
    kits::{KitId, Kits},
    message_latency::{format_latency, latency_of, muted_colour, remember_muted_colour},
    platforms::{
        PLATFORM_COUNT, Place, STATUS_COUNT, platforms_in_member_list, platforms_of_author,
        refresh_in_background, remember_colours, shows, status_colour, statuses,
    },
    plugin_switches,
    settings_icon::{icon_index, icon_names},
    theme_colours::{self, ThemeNames},
    widgets::ButtonKit,
};
use crate::{
    hook::{HookError, InlineHook},
    image::{Located, MainImage},
    parts::{self, Part},
    registry::{Found, Hook, Need},
};

const ROW_ID: &[u8] = b"member-row-";
const MESSAGE_TIME: &[u8] = b"message-time-text";
const NAME_PROBE: &[u8] = b"name-probe-";
const HEADER_REACH: usize = 0x800;
const NAME_BUILDER_DECODE: usize = 0x400;
const NAME_PROBE_WITHIN: usize = 0x40;
const SPILL_REACH: usize = 0x100;
const CONTAINER_REACH: usize = 0x800;
const CONTAINER_DECODE: usize = 0x100;
const TAGGED_CONTAINER_DECODE: usize = 0x400;
const CONSUMER_DECODE: usize = 0x200;
const HELPER_DECODE: usize = 0x80;
const MESSAGE_SITES: usize = 4;
const ITEMS_READ: usize = 4;
const TAGGED_ITEM_BYTES: usize = 16;
const MIN_TAGGED_ITEMS: usize = 2;
const MAX_ITEM_TAG: u64 = 8;
const TAG_END_WITHIN: usize = 8;
const STACK_ARG_WITHIN: usize = 16;
const CONTAINER_ARGUMENTS: usize = 4;
const ITEM_WORDS_STORED: [usize; 3] = [0, 1, 2];
const ARGUMENT_REGISTERS: [Register; CONTAINER_ARGUMENTS] =
    [Register::RDI, Register::RSI, Register::RDX, Register::RCX];
const CALL_CLOBBERED: [usize; 9] = [0, 1, 2, 6, 7, 8, 9, 10, 11];
const STRING_CLOBBERED: [usize; 3] = [1, 6, 7];
const WIDE_CLOBBERED: [usize; 2] = [0, 2];
const INLINE_ANCHOR: &[u8] = b"display:inline;margin-inline-end:0.25rem";
const LINE_CALLS: usize = 16;
const ROW_SETTERS: usize = 2;
const STORE_DECODE: usize = 0x40;
const SETTER_AFTER_SPACING: usize = 2;
const CSS_SETTER_REACH: usize = 0x20;
const ID_READ_REACH: usize = 0x40;
const SYNC_TRIES: usize = 16;
const CROWN_REACH: usize = 0x2000;
const WRAPPER_DECODE: usize = 0x40;
const BUILDER_DECODE: usize = 0x400;
const CALL_LEN: usize = 6;
const WORD: usize = size_of::<usize>();
const SITES: usize = 6;
const SPEC_BYTES: usize = 64;
const ICON_ID_BYTES: usize = 2;
const CROWN_ICON: &str = "Crown";
pub const PLATFORM_ICONS: [&str; PLATFORM_COUNT] =
    ["Screen", "MobilePhone", "GlobeEarth", "GameController"];
const STATUS_TOKENS: [&[u8]; STATUS_COUNT] = [
    b"icon-status-online",
    b"icon-status-idle",
    b"icon-status-dnd",
];
const MUTED_TOKEN: &[u8] = b"text-muted";
const HEADING_PREFIX: &[u8] = b"heading-";
const FONT_PREFIX: &[u8] = b"gg sans";
const TEXT_HELPER_DECODE: usize = 0x80;
const INTO_CHILD_DECODE: usize = 0x100;
const DROP_STRING_DECODE: usize = 0x80;
const DROP_CHAIN_HOPS: usize = 3;
const TYPOGRAPHY_BODY_DECODE: usize = 0x140;
const COLOUR_LOAD_WINDOW: usize = 8;
const CTX_LOAD_WINDOW: usize = 6;
const VARIANT_SETUP_WINDOW: usize = 8;
const RAW_STRING_WORDS: usize = 3;
const CAP_TEST_WINDOW: usize = 3;
const HSLA_BYTES: u64 = 4;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SpecLayout {
    template: [u8; SPEC_BYTES],
    len: usize,
    size_at: usize,
    colour_at: usize,
    icon_at: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UiScale {
    read: usize,
    key: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CrownCalls {
    pub new: usize,
    pub style: usize,
    pub set: usize,
    pub set_value: u64,
    pub scale: usize,
    pub scale_in_slot: bool,
    pub scale_key: usize,
    pub factor_at: usize,
    pub theme_at: usize,
    pub icon: usize,
    pub append: usize,
    pub spec: SpecLayout,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Site {
    pub call: usize,
    pub id_slot: usize,
    pub builder: usize,
    pub crown: CrownCalls,
    pub factor: f32,
    pub line: [Option<usize>; LINE_CALLS],
    pub gap: Option<Gap>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Gap {
    pub spacing: usize,
    pub units: u64,
    pub setter: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HeaderItems {
    Words {
        argument: usize,
    },
    Tagged {
        count: usize,
        node_tag: u32,
        none_tag: u32,
        node_at: usize,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RawStringLayout {
    pub cap_word: usize,
    pub ptr_word: usize,
    pub len_word: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TextNodeCalls {
    pub typography: usize,
    pub variant: u32,
    pub nowrap: Option<usize>,
    pub text_color: usize,
    pub child_text: usize,
    pub string_layout: RawStringLayout,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HeaderColour {
    pub ctx_slot: usize,
    pub colour_offset: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MessageSite {
    pub call: usize,
    pub container: usize,
    pub item_wrap: usize,
    pub message_slot: usize,
    pub items: HeaderItems,
    pub text_node: Option<TextNodeCalls>,
    pub header_colour: Option<HeaderColour>,
}

#[derive(Clone, Copy, Debug)]
pub struct Kit {
    icons: [Option<u16>; PLATFORM_COUNT],
    colours: [Option<usize>; STATUS_COUNT],
    muted_colour: Option<usize>,
    sites: [Option<Site>; SITES],
    messages: [Option<MessageSite>; MESSAGE_SITES],
    row: Option<[usize; ROW_SETTERS]>,
}

#[repr(C, align(16))]
struct Spec([u8; SPEC_BYTES]);

#[repr(C, align(16))]
struct TaggedItems([u8; ITEMS_READ * TAGGED_ITEM_BYTES]);

type BuilderFn = extern "C-unwind" fn(u64, *const u8) -> u64;
type NewFn = extern "C-unwind" fn() -> u64;
type NodeFn = extern "C-unwind" fn(u64) -> u64;
type SetFn = extern "C-unwind" fn(u64, u64) -> u64;
type ScaleFn = extern "C-unwind" fn(usize) -> f32;
type IconFn = extern "C-unwind" fn(u64, *const u8) -> u64;
type AppendFn = extern "C-unwind" fn(u64, u64) -> u64;
type SpacingFn = extern "C-unwind" fn(u64) -> f32;
type GapFn = extern "C-unwind" fn(u64, f32) -> u64;
type TypographyFn = extern "C-unwind" fn(u64, u32) -> u64;
type TextColorFn = extern "C-unwind" fn(u64, u32) -> u64;
type ChildTextFn = extern "C-unwind" fn(u64, *mut usize) -> u64;
type ContainerFn = extern "C-unwind" fn(u64, u64, u64, u64) -> u64;
type TaggedContainerFn = extern "C-unwind" fn(u64, u64, u64, u64, u64, u64, f32, *const u8) -> u64;

static KIT: OnceLock<Kit> = OnceLock::new();

impl SpecLayout {
    fn filled(&self, size: f32, colour: u32, icon: u16) -> Spec {
        let mut spec = Spec([0; SPEC_BYTES]);

        spec.0[..self.len].copy_from_slice(&self.template[..self.len]);
        spec.0[self.size_at..self.size_at + 4].copy_from_slice(&size.to_le_bytes());
        spec.0[self.colour_at..self.colour_at + 4].copy_from_slice(&colour.to_le_bytes());
        spec.0[self.icon_at..self.icon_at + ICON_ID_BYTES].copy_from_slice(&icon.to_le_bytes());

        spec
    }
}

pub fn id_slot(instructions: &[Instruction], anchor: usize) -> Option<usize> {
    if instructions.last()?.next_ip() as usize != anchor {
        return None;
    }

    instructions
        .iter()
        .rev()
        .find(|instruction| is_stack_read(instruction))
        .map(|instruction| instruction.memory_displacement64() as usize)
}

fn stores_at(instruction: &Instruction, base: Register, offset: i64) -> bool {
    instruction.op_count() > 0
        && instruction.op0_kind() == OpKind::Memory
        && instruction.memory_base() == base
        && instruction.memory_index() == Register::None
        && !matches!(instruction.mnemonic(), Mnemonic::Cmp | Mnemonic::Test)
        && instruction.memory_displacement64() as i64 == offset
}

fn moves_stack(instruction: &Instruction) -> bool {
    matches!(
        instruction.mnemonic(),
        Mnemonic::Add | Mnemonic::Sub | Mnemonic::Ret
    ) && (instruction.mnemonic() == Mnemonic::Ret
        || instruction.op0_kind() == OpKind::Register
            && instruction.op0_register() == Register::RSP)
}

pub fn crown_call(
    instructions: &[Instruction],
    id_slot: usize,
    is_crown: impl Fn(usize) -> bool,
) -> Option<usize> {
    let mut depth: i64 = 0;

    for instruction in instructions {
        if moves_stack(instruction) || stores_at(instruction, Register::RSP, id_slot as i64 + depth)
        {
            return None;
        }

        match instruction.mnemonic() {
            Mnemonic::Push => depth += WORD as i64,
            Mnemonic::Pop => depth -= WORD as i64,
            _ => {}
        }

        if depth == 0
            && let Some(slot) = slot_call(instruction)
            && is_crown(slot)
        {
            return Some(instruction.ip() as usize);
        }
    }

    None
}

fn immediate_into_rsi(between: &[Instruction]) -> Option<u64> {
    between.windows(2).find_map(|pair| {
        let pushed = pair[0].mnemonic() == Mnemonic::Push
            && pair[1].mnemonic() == Mnemonic::Pop
            && pair[1].op0_register() == Register::RSI;
        let moved = pair[1].mnemonic() == Mnemonic::Mov
            && pair[1].op0_kind() == OpKind::Register
            && matches!(pair[1].op0_register(), Register::ESI | Register::RSI)
            && pair[1].op1_kind() != OpKind::Register
            && pair[1].op1_kind() != OpKind::Memory;

        if pushed {
            Some(pair[0].immediate(0))
        } else if moved {
            Some(pair[1].immediate(1))
        } else {
            None
        }
    })
}

fn is_icon_store(instruction: &Instruction, crown: u16) -> bool {
    instruction.mnemonic() == Mnemonic::Mov
        && instruction.op0_kind() == OpKind::Memory
        && instruction.op1_kind() == OpKind::Immediate32
        && instruction.memory_size().size() == 4
        && instruction.immediate32() as u16 == crown
}

pub fn spec_layout(stores: &[Instruction], base: Register, icon_store: u64) -> Option<SpecLayout> {
    let mut template = [0_u8; SPEC_BYTES];
    let mut covered = [false; SPEC_BYTES];
    let (mut size_at, mut colour_at, mut icon_at) = (None, None, None);

    for instruction in stores.iter().filter(|instruction| {
        instruction.op_count() > 0
            && instruction.op0_kind() == OpKind::Memory
            && instruction.memory_base() == base
    }) {
        let at = usize::try_from(instruction.memory_displacement64()).ok()?;
        let width = instruction.memory_size().size();

        if instruction.memory_index() != Register::None || at + width > SPEC_BYTES {
            return None;
        }

        let immediate = matches!(
            instruction.op1_kind(),
            OpKind::Immediate8to32
                | OpKind::Immediate8to64
                | OpKind::Immediate32
                | OpKind::Immediate32to64
        );

        match (instruction.mnemonic(), immediate) {
            (Mnemonic::And, true) if instruction.immediate(1) == 0 => {}

            (Mnemonic::Mov, true) => {
                let bytes = instruction.immediate(1).to_le_bytes();

                template[at..at + width].copy_from_slice(&bytes[..width]);

                if instruction.ip() == icon_store {
                    icon_at = Some(at);
                }
            }

            (Mnemonic::Movss, false) if width == 4 => size_at = Some(at),

            (Mnemonic::Mov, false) if width == 4 && instruction.op1_kind() == OpKind::Register => {
                if colour_at.replace(at).is_some() {
                    return None;
                }
            }

            _ => return None,
        }

        covered[at..at + width].fill(true);
    }

    let len = covered.iter().rposition(|byte| *byte)? + 1;

    covered[..len]
        .iter()
        .all(|byte| *byte)
        .then_some(SpecLayout {
            template,
            len,
            size_at: size_at?,
            colour_at: colour_at?,
            icon_at: icon_at?,
        })
}

pub fn crown_calls(instructions: &[Instruction], crown: u16) -> Option<CrownCalls> {
    let calls: Vec<(usize, usize)> = instructions
        .iter()
        .enumerate()
        .filter_map(|(index, instruction)| Some((index, slot_call(instruction)?)))
        .collect();

    let store = instructions
        .iter()
        .position(|instruction| is_icon_store(instruction, crown))?;

    let &[(_, new), (style_at, style), (set_at, set), ..] = &calls[..] else {
        return None;
    };
    let mut after = calls.iter().filter(|(index, _)| *index > store);

    let (&(icon_at, icon), &(_, append)) = (after.next()?, after.next()?);

    let scaled = instructions[..store].iter().rposition(|instruction| {
        instruction.mnemonic() == Mnemonic::Mulss
            && instruction.op0_register() == Register::XMM0
            && instruction.is_ip_rel_memory_operand()
    })?;
    let scale_call = scaled.checked_sub(1)?;
    let (scale, scale_in_slot) = called_by(&instructions[scale_call])?;
    let base = instructions[store].memory_base();

    Some(CrownCalls {
        new,
        style,
        set,
        set_value: immediate_into_rsi(&instructions[style_at..set_at])?,
        scale,
        scale_in_slot,
        scale_key: scale_call
            .checked_sub(1)
            .and_then(|at| lea_into_rdi(&instructions[at]))
            .unwrap_or(0),
        factor_at: instructions[scaled].ip_rel_memory_address() as usize,
        theme_at: theme_argument_at(&instructions[..icon_at], base)?,
        icon,
        append,
        spec: spec_layout(
            &instructions[scaled + 1..icon_at],
            base,
            instructions[store].ip(),
        )?,
    })
}

fn called_by(instruction: &Instruction) -> Option<(usize, bool)> {
    if let Some(slot) = slot_call(instruction) {
        return Some((slot, true));
    }

    (instruction.mnemonic() == Mnemonic::Call && instruction.op0_kind() == OpKind::NearBranch64)
        .then(|| (instruction.near_branch_target() as usize, false))
}

fn lea_into_rdi(instruction: &Instruction) -> Option<usize> {
    (instruction.mnemonic() == Mnemonic::Lea
        && instruction.op0_register() == Register::RDI
        && instruction.is_ip_rel_memory_operand())
    .then(|| instruction.ip_rel_memory_address() as usize)
}

fn writes(instruction: &Instruction, register: Register) -> bool {
    clobbered(instruction).contains(&gpr(register).unwrap_or(GPRS))
}

fn last_write(instructions: &[Instruction], register: Register) -> Option<&Instruction> {
    instructions
        .iter()
        .rev()
        .find(|instruction| writes(instruction, register))
}

pub fn theme_argument_at(before_icon: &[Instruction], spec_base: Register) -> Option<usize> {
    let colour_store = before_icon.iter().rposition(|instruction| {
        instruction.mnemonic() == Mnemonic::Mov
            && instruction.op0_kind() == OpKind::Memory
            && instruction.memory_base() == spec_base
            && instruction.op1_kind() == OpKind::Register
            && instruction.op1_register().is_gpr32()
    })?;
    let colour = before_icon[colour_store].op1_register();

    let field_load = before_icon[..colour_store]
        .iter()
        .rposition(|instruction| writes(instruction, colour))?;
    let load = &before_icon[field_load];

    if load.mnemonic() != Mnemonic::Mov
        || load.op1_kind() != OpKind::Memory
        || load.memory_index() != Register::None
    {
        return None;
    }

    let theme = load.memory_base();
    let theme_load = before_icon[..field_load]
        .iter()
        .rposition(|instruction| writes(instruction, theme))?;
    let loaded = &before_icon[theme_load];

    let from_argument = loaded.mnemonic() == Mnemonic::Mov
        && loaded.op1_kind() == OpKind::Memory
        && loaded.memory_base() == Register::RSI
        && loaded.memory_index() == Register::None
        && last_write(&before_icon[..theme_load], Register::RSI).is_none();

    from_argument.then(|| loaded.memory_displacement64() as usize)
}

fn crown_of(image: &MainImage, builder: usize, crown: u16) -> Option<CrownCalls> {
    let instructions = until_return(decode(image.code(builder, BUILDER_DECODE)?, builder));

    let calls = crown_calls(&instructions, crown)?;

    let slots = [calls.new, calls.style, calls.set, calls.icon, calls.append];
    let targets: Option<Vec<usize>> = slots
        .iter()
        .map(|slot| read_word(image, *slot).filter(|target| image.is_code(*target)))
        .collect();
    let [new, style, set, icon, append] = targets?[..] else {
        return None;
    };
    let scale = if calls.scale_in_slot {
        read_word(image, calls.scale).filter(|target| image.is_code(*target))?
    } else {
        calls.scale
    };

    Some(CrownCalls {
        new,
        style,
        set,
        scale,
        scale_in_slot: false,
        icon,
        append,
        ..calls
    })
}

fn row_id_slot(image: &MainImage, lea: usize) -> Option<usize> {
    let (from, code) = image.code_before(lea, ID_READ_REACH)?;

    (0..SYNC_TRIES).find_map(|skip| id_slot(&decode(code.get(skip..)?, from + skip), lea))
}

fn row_sites(image: &MainImage, crown: u16) -> Vec<Site> {
    let texts: Vec<usize> = image
        .find_data(ROW_ID)
        .into_iter()
        .filter(|text| {
            image
                .readable(text + ROW_ID.len(), 1)
                .is_some_and(|next| !next[0].is_ascii_lowercase())
        })
        .collect();
    let anchors: Vec<usize> = texts.iter().flat_map(|&text| [text, text - 1]).collect();

    let builder_of = |slot: usize| {
        let builder = read_word(image, slot).filter(|builder| image.is_code(*builder))?;

        Some((builder, crown_of(image, builder, crown)?))
    };

    let anchors = image.lea_references(&anchors);

    let mut sites: Vec<Site> = anchors
        .iter()
        .filter_map(|&lea| {
            let id_slot = row_id_slot(image, lea);
            let id_slot = id_slot?;
            let after = decode(image.code(lea, CROWN_REACH)?, lea);

            let call = crown_call(&after, id_slot, |slot| builder_of(slot).is_some())?;
            let called = after
                .iter()
                .find(|instruction| instruction.ip() as usize == call)?;
            let (builder, crown) = builder_of(slot_call(called)?)?;
            let factor = image.readable(crown.factor_at, 4)?.try_into().ok()?;

            let before_call = &after[..after
                .iter()
                .position(|instruction| instruction.ip() as usize == call)?];
            let targets: Vec<usize> = before_call
                .iter()
                .filter_map(slot_call)
                .filter_map(|slot| read_word(image, slot))
                .collect();
            let made = targets.iter().rposition(|target| *target == crown.new)?;
            let made_at = before_call.iter().rposition(|instruction| {
                slot_call(instruction).and_then(|slot| read_word(image, slot)) == Some(crown.new)
            })?;

            Some(Site {
                call,
                id_slot,
                builder,
                crown,
                factor: f32::from_le_bytes(factor),
                line: filled(
                    targets[made + 1..]
                        .iter()
                        .copied()
                        .take(LINE_CALLS)
                        .collect(),
                )?,
                gap: line_gap(&before_call[made_at..], |slot| read_word(image, slot)),
            })
        })
        .collect();

    sites.sort_unstable_by_key(|site| site.call);
    sites.dedup_by_key(|site| site.call);

    let calls: Vec<usize> = sites.iter().map(|site| site.call).collect();

    report_unread(image, &anchors, &calls, "the member row");

    sites
}

pub fn calls_into(
    instructions: &[Instruction],
    starts: &[usize],
    within: usize,
    slot_target: impl Fn(usize) -> Option<usize>,
) -> bool {
    instructions.iter().any(|instruction| {
        let target = match slot_call(instruction) {
            Some(slot) => slot_target(slot),
            None => (instruction.mnemonic() == Mnemonic::Call
                && instruction.op0_kind() == OpKind::NearBranch64)
                .then(|| instruction.near_branch_target() as usize),
        };

        target.is_some_and(|target| {
            starts
                .iter()
                .any(|start| (target..target + within).contains(start))
        })
    })
}

fn moved_between(instruction: &Instruction) -> Option<(usize, usize)> {
    let moves = instruction.mnemonic() == Mnemonic::Mov
        && instruction.op0_kind() == OpKind::Register
        && instruction.op1_kind() == OpKind::Register
        && instruction.op0_register().is_gpr64()
        && instruction.op1_register().is_gpr64();

    moves.then(|| {
        Some((
            gpr(instruction.op0_register())?,
            gpr(instruction.op1_register())?,
        ))
    })?
}

fn clobbered(instruction: &Instruction) -> Vec<usize> {
    let mut written: Vec<usize> = match instruction.mnemonic() {
        Mnemonic::Call => CALL_CLOBBERED.to_vec(),
        Mnemonic::Movsb
        | Mnemonic::Movsw
        | Mnemonic::Movsd
        | Mnemonic::Movsq
        | Mnemonic::Stosb
        | Mnemonic::Stosw
        | Mnemonic::Stosd
        | Mnemonic::Stosq => STRING_CLOBBERED.to_vec(),

        Mnemonic::Mul | Mnemonic::Div | Mnemonic::Idiv | Mnemonic::Cqo | Mnemonic::Cdq => {
            WIDE_CLOBBERED.to_vec()
        }

        _ => Vec::new(),
    };

    let writes_first = instruction.op_count() > 0
        && instruction.op0_kind() == OpKind::Register
        && !matches!(
            instruction.mnemonic(),
            Mnemonic::Push | Mnemonic::Cmp | Mnemonic::Test | Mnemonic::Bt
        );

    if writes_first && let Some(index) = gpr(instruction.op0_register()) {
        written.push(index);
    }

    if instruction.mnemonic() == Mnemonic::Xchg
        && instruction.op1_kind() == OpKind::Register
        && let Some(index) = gpr(instruction.op1_register())
    {
        written.push(index);
    }

    written
}

pub fn rdi_spill(instructions: &[Instruction]) -> Option<(usize, usize)> {
    let rdi = gpr(Register::RDI)?;
    let entered = instructions
        .iter()
        .rposition(|instruction| {
            matches!(
                instruction.mnemonic(),
                Mnemonic::Ret | Mnemonic::Int3 | Mnemonic::Jmp | Mnemonic::Ud2
            )
        })
        .map_or(0, |at| at + 1);
    let instructions = &instructions[entered..];

    let mut holder = rdi;
    let mut defined = 0;

    for (at, instruction) in instructions.iter().enumerate().rev() {
        match moved_between(instruction) {
            Some((to, from)) if to == holder => holder = from,

            _ if clobbered(instruction).contains(&holder) => {
                defined = at + 1;

                break;
            }

            _ => {}
        }
    }

    let mut holders = vec![holder];
    let mut spill = None;

    for instruction in &instructions[defined..] {
        let stored = instruction.mnemonic() == Mnemonic::Mov
            && instruction.op0_kind() == OpKind::Memory
            && instruction.memory_base() == Register::RSP
            && instruction.memory_index() == Register::None
            && instruction.op1_kind() == OpKind::Register
            && instruction.op1_register().is_gpr64()
            && gpr(instruction.op1_register()).is_some_and(|from| holders.contains(&from));

        if stored {
            spill = Some((
                instruction.ip() as usize,
                instruction.memory_displacement64() as usize,
            ));
        }

        match moved_between(instruction) {
            Some((to, from)) if holders.contains(&from) => {
                if !holders.contains(&to) {
                    holders.push(to);
                }
            }

            _ => {
                let written = clobbered(instruction);

                holders.retain(|held| !written.contains(held));
            }
        }
    }

    spill.filter(|_| holders.contains(&rdi))
}

pub fn rdi_stack_load(instructions: &[Instruction]) -> Option<(usize, usize)> {
    let mut holder = gpr(Register::RDI)?;

    for instruction in instructions.iter().rev() {
        if matches!(
            instruction.mnemonic(),
            Mnemonic::Ret | Mnemonic::Int3 | Mnemonic::Jmp | Mnemonic::Ud2
        ) {
            return None;
        }

        if let Some((to, from)) = moved_between(instruction)
            && to == holder
        {
            holder = from;

            continue;
        }

        if is_stack_read(instruction) && gpr(instruction.op0_register()) == Some(holder) {
            return Some((
                instruction.ip() as usize,
                instruction.memory_displacement64() as usize,
            ));
        }

        if clobbered(instruction).contains(&holder) {
            return None;
        }
    }

    None
}

pub fn slot_at_call(instructions: &[Instruction], slot: usize) -> Option<usize> {
    let mut depth: i64 = 0;

    for instruction in instructions {
        let on_rsp = instruction.op0_kind() == OpKind::Register
            && instruction.op0_register() == Register::RSP;

        if instruction.mnemonic() == Mnemonic::Ret
            || instruction.mnemonic() != Mnemonic::Push
                && stores_at(instruction, Register::RSP, slot as i64 + depth)
        {
            return None;
        }

        match instruction.mnemonic() {
            Mnemonic::Push => depth += WORD as i64,
            Mnemonic::Pop => depth -= WORD as i64,

            Mnemonic::Add | Mnemonic::Sub if on_rsp => {
                if !matches!(
                    instruction.op1_kind(),
                    OpKind::Immediate8to64 | OpKind::Immediate32to64
                ) {
                    return None;
                }

                let moved = instruction.immediate(1) as i64;

                depth += if instruction.mnemonic() == Mnemonic::Sub {
                    moved
                } else {
                    -moved
                };
            }

            _ if on_rsp => return None,
            _ => {}
        }
    }

    usize::try_from(slot as i64 + depth).ok()
}

pub fn slot_kept(instructions: &[Instruction], slot: usize) -> bool {
    slot_at_call(instructions, slot) == Some(slot)
}

fn container_frame(body: &[Instruction]) -> Option<usize> {
    let pushes = body
        .iter()
        .take_while(|instruction| instruction.mnemonic() == Mnemonic::Push)
        .count();
    let sub = body.get(pushes)?;

    (sub.mnemonic() == Mnemonic::Sub
        && sub.op0_kind() == OpKind::Register
        && sub.op0_register() == Register::RSP
        && matches!(
            sub.op1_kind(),
            OpKind::Immediate8to64 | OpKind::Immediate32to64
        ))
    .then(|| pushes * WORD + sub.immediate(1) as usize)
}

fn reads_above_first_stack_arg(body: &[Instruction], first_arg: usize) -> bool {
    body.iter().any(|instruction| {
        (0..instruction.op_count()).any(|operand| instruction.op_kind(operand) == OpKind::Memory)
            && instruction.memory_base() == Register::RSP
            && instruction.memory_index() == Register::None
            && instruction.memory_displacement64() as usize > first_arg
    })
}

fn stores_xmm0_and_leaves_xmm1(body: &[Instruction]) -> bool {
    let first_call = body
        .iter()
        .position(|instruction| instruction.mnemonic() == Mnemonic::Call)
        .unwrap_or(body.len());
    let entry = &body[..first_call];

    let stores_xmm0 = entry.iter().any(|instruction| {
        instruction.mnemonic() == Mnemonic::Movss
            && instruction.op0_kind() == OpKind::Memory
            && instruction.op1_kind() == OpKind::Register
            && instruction.op1_register() == Register::XMM0
    });
    let reads_xmm1_first = body.iter().find_map(|instruction| {
        let writes_xmm1 = instruction.op_count() > 0
            && instruction.op0_kind() == OpKind::Register
            && instruction.op0_register() == Register::XMM1
            && !matches!(
                instruction.mnemonic(),
                Mnemonic::Comiss | Mnemonic::Ucomiss | Mnemonic::Comisd | Mnemonic::Ucomisd
            );
        let reads_xmm1 = (1..instruction.op_count()).any(|operand| {
            instruction.op_kind(operand) == OpKind::Register
                && instruction.op_register(operand) == Register::XMM1
        }) || (instruction.op_count() > 0
            && instruction.op0_kind() == OpKind::Register
            && instruction.op0_register() == Register::XMM1
            && matches!(
                instruction.mnemonic(),
                Mnemonic::Addss
                    | Mnemonic::Subss
                    | Mnemonic::Mulss
                    | Mnemonic::Divss
                    | Mnemonic::Comiss
                    | Mnemonic::Ucomiss
            ));

        if reads_xmm1 {
            Some(true)
        } else if writes_xmm1 {
            Some(false)
        } else {
            None
        }
    });

    stores_xmm0 && reads_xmm1_first != Some(true)
}

pub fn tagged_items_copied(body: &[Instruction], first_arg: usize) -> Option<(usize, usize)> {
    let mut holders: Vec<usize> = Vec::new();
    let mut offsets: Vec<usize> = Vec::new();
    let mut last_copy = None;

    for (at, instruction) in body.iter().enumerate() {
        if instruction.mnemonic() == Mnemonic::Movups
            && instruction.op0_kind() == OpKind::Register
            && instruction.op0_register().is_xmm()
            && instruction.op1_kind() == OpKind::Memory
            && instruction.memory_index() == Register::None
            && gpr(instruction.memory_base()).is_some_and(|base| holders.contains(&base))
        {
            offsets.push(instruction.memory_displacement64() as usize);
            last_copy = Some(at);

            continue;
        }

        if is_stack_read(instruction)
            && instruction.memory_displacement64() as usize == first_arg
            && let Some(into) = gpr(instruction.op0_register())
        {
            if !holders.contains(&into) {
                holders.push(into);
            }

            continue;
        }

        if let Some((to, from)) = moved_between(instruction)
            && holders.contains(&from)
        {
            if !holders.contains(&to) {
                holders.push(to);
            }

            continue;
        }

        let written = clobbered(instruction);

        holders.retain(|held| !written.contains(held));
    }

    offsets.sort_unstable();
    offsets.dedup();

    let count = offsets.len();
    let contiguous = (MIN_TAGGED_ITEMS..=ITEMS_READ).contains(&count)
        && offsets
            .iter()
            .enumerate()
            .all(|(index, offset)| *offset == index * TAGGED_ITEM_BYTES);

    contiguous.then_some((count, last_copy?))
}

pub fn item_helper_layout(
    body: &[Instruction],
    slot_target: impl Fn(usize) -> Option<usize>,
    item_wrap: usize,
) -> Option<(u32, usize)> {
    let spacer_tag = body.iter().find_map(|instruction| {
        (instruction.mnemonic() == Mnemonic::Cmp
            && instruction.op0_kind() == OpKind::Memory
            && instruction.memory_base() == Register::RDI
            && instruction.memory_index() == Register::None
            && instruction.memory_displacement64() == 0
            && instruction.memory_size().size() == 4
            && matches!(
                instruction.op1_kind(),
                OpKind::Immediate8to32 | OpKind::Immediate32
            ))
        .then(|| u32::try_from(instruction.immediate(1)).ok())
        .flatten()
    })?;

    let wraps_spacer = body.iter().any(|instruction| {
        instruction.mnemonic() == Mnemonic::Jmp
            && instruction.is_ip_rel_memory_operand()
            && slot_target(instruction.ip_rel_memory_address() as usize) == Some(item_wrap)
    });

    let node_at = body.iter().find_map(|instruction| {
        (instruction.mnemonic() == Mnemonic::Mov
            && instruction.op0_kind() == OpKind::Register
            && instruction.op0_register() == Register::RAX
            && instruction.op1_kind() == OpKind::Memory
            && instruction.memory_base() == Register::RDI
            && instruction.memory_index() == Register::None
            && instruction.memory_displacement64() > 0)
            .then(|| instruction.memory_displacement64() as usize)
    })?;

    (wraps_spacer && node_at + WORD <= TAGGED_ITEM_BYTES).then_some((spacer_tag, node_at))
}

pub fn consumer_none_tag(body: &[Instruction]) -> Option<u32> {
    body.iter().enumerate().find_map(|(at, instruction)| {
        let is_tag_compare = instruction.mnemonic() == Mnemonic::Cmp
            && instruction.op0_kind() == OpKind::Register
            && instruction.op0_register().is_gpr32()
            && matches!(
                instruction.op1_kind(),
                OpKind::Immediate8to32 | OpKind::Immediate32
            );

        if !is_tag_compare {
            return None;
        }

        let tag = instruction.immediate(1);

        if tag > MAX_ITEM_TAG {
            return None;
        }

        let register = instruction.op0_register();
        let checks_end = body
            .get(at + 1..)?
            .iter()
            .take(TAG_END_WITHIN)
            .any(|following| {
                following.mnemonic() == Mnemonic::Cmp
                    && following.op0_kind() == OpKind::Register
                    && following.op0_register() == register
                    && matches!(
                        following.op1_kind(),
                        OpKind::Immediate8to32 | OpKind::Immediate32
                    )
                    && following.immediate(1) as u32 == u32::MAX
            });

        checks_end.then_some(tag as u32)
    })
}

fn immediate_into_gpr32(instruction: &Instruction) -> Option<(Register, u32)> {
    if instruction.mnemonic() == Mnemonic::Xor
        && instruction.op0_kind() == OpKind::Register
        && instruction.op0_register().is_gpr32()
        && instruction.op1_kind() == OpKind::Register
        && instruction.op1_register() == instruction.op0_register()
    {
        return Some((instruction.op0_register(), 0));
    }

    (instruction.mnemonic() == Mnemonic::Mov
        && instruction.op0_kind() == OpKind::Register
        && instruction.op0_register().is_gpr32()
        && instruction.op1_kind() == OpKind::Immediate32)
        .then(|| (instruction.op0_register(), instruction.immediate32()))
}

pub fn caller_node_tag(after_wrap: &[Instruction], none_tag: u32, node_at: usize) -> Option<u32> {
    let (tag_register, node_tag) = immediate_into_gpr32(after_wrap.first()?)?;

    if node_tag == none_tag {
        return None;
    }

    let sets_none = after_wrap
        .get(1..4)?
        .iter()
        .any(|instruction| immediate_into_gpr32(instruction) == Some((tag_register, none_tag)));

    if !sets_none {
        return None;
    }

    let stores_pair = after_wrap.iter().any(|store| {
        let stores_tag = store.mnemonic() == Mnemonic::Mov
            && store.op0_kind() == OpKind::Memory
            && store.memory_base() == Register::RSP
            && store.memory_index() == Register::None
            && store.op1_kind() == OpKind::Register
            && store.op1_register() == tag_register;

        if !stores_tag {
            return false;
        }

        let tag_slot = store.memory_displacement64();

        after_wrap.iter().any(|node| {
            node.mnemonic() == Mnemonic::Mov
                && node.op0_kind() == OpKind::Memory
                && node.memory_base() == Register::RSP
                && node.memory_index() == Register::None
                && node.memory_displacement64() == tag_slot + node_at as u64
                && node.op1_kind() == OpKind::Register
                && node.op1_register() == Register::RAX
        })
    });

    stores_pair.then_some(node_tag)
}

pub fn passes_stack_items(before_call: &[Instruction]) -> bool {
    let Some((at, mut holder)) = before_call
        .iter()
        .enumerate()
        .rev()
        .take(STACK_ARG_WITHIN)
        .find_map(|(at, instruction)| {
            if instruction.mnemonic() == Mnemonic::Push
                && instruction.op0_kind() == OpKind::Register
                && instruction.op0_register().is_gpr64()
            {
                return Some((at, gpr(instruction.op0_register())?));
            }

            let stores_top = instruction.mnemonic() == Mnemonic::Mov
                && instruction.op0_kind() == OpKind::Memory
                && instruction.memory_base() == Register::RSP
                && instruction.memory_index() == Register::None
                && instruction.memory_displacement64() == 0
                && instruction.op1_kind() == OpKind::Register
                && instruction.op1_register().is_gpr64();

            stores_top.then(|| Some((at, gpr(instruction.op1_register())?)))?
        })
    else {
        return false;
    };

    for instruction in before_call[..at].iter().rev() {
        if let Some((to, from)) = moved_between(instruction)
            && to == holder
        {
            holder = from;

            continue;
        }

        if instruction.mnemonic() == Mnemonic::Lea
            && instruction.op0_kind() == OpKind::Register
            && gpr(instruction.op0_register()) == Some(holder)
            && instruction.memory_base() == Register::RSP
            && instruction.memory_index() == Register::None
        {
            return true;
        }

        if clobbered(instruction).contains(&holder) {
            return false;
        }
    }

    false
}

fn tagged_container_layout(
    image: &MainImage,
    container: usize,
    new: usize,
    item_wrap: usize,
    after_wrap: &[Instruction],
) -> Option<HeaderItems> {
    let body = until_return(decode(
        image.code(container, TAGGED_CONTAINER_DECODE)?,
        container,
    ));

    if body.last()?.mnemonic() != Mnemonic::Ret {
        return None;
    }

    let frame = container_frame(&body)?;
    let first_arg = frame + WORD;

    if reads_above_first_stack_arg(&body, first_arg) || !stores_xmm0_and_leaves_xmm1(&body) {
        return None;
    }

    let target_of = |slot| read_word(image, slot).filter(|target| image.is_code(*target));
    let real_new = behind_thunk(image, new);

    let calls_new = body.iter().any(|instruction| {
        slot_call(instruction)
            .and_then(target_of)
            .is_some_and(|target| behind_thunk(image, target) == real_new)
    });

    if !calls_new {
        return None;
    }

    let (count, last_copy) = tagged_items_copied(&body, first_arg)?;
    let consumer = body[last_copy + 1..]
        .iter()
        .find_map(slot_call)
        .and_then(target_of)?;
    let consumer_body = until_return(decode(image.code(consumer, CONSUMER_DECODE)?, consumer));

    let none_tag = consumer_none_tag(&consumer_body)?;
    let (spacer_tag, node_at) = consumer_body.iter().find_map(|instruction| {
        let is_got_load = instruction.mnemonic() == Mnemonic::Mov
            && instruction.op0_kind() == OpKind::Register
            && instruction.op0_register().is_gpr64()
            && instruction.is_ip_rel_memory_operand();

        if !is_got_load {
            return None;
        }

        let helper = target_of(instruction.ip_rel_memory_address() as usize)?;
        let helper_body = until_return(decode(image.code(helper, HELPER_DECODE)?, helper));

        item_helper_layout(&helper_body, target_of, item_wrap)
    })?;

    let node_tag = caller_node_tag(after_wrap, none_tag, node_at)?;

    (node_tag != spacer_tag).then_some(HeaderItems::Tagged {
        count,
        node_tag,
        none_tag,
        node_at,
    })
}

fn until_tail(instructions: Vec<Instruction>) -> Vec<Instruction> {
    let end = instructions
        .iter()
        .position(|instruction| {
            matches!(instruction.mnemonic(), Mnemonic::Ret | Mnemonic::Jmp)
                && (instruction.mnemonic() == Mnemonic::Ret
                    || instruction.op0_kind() == OpKind::Memory)
        })
        .map_or(instructions.len(), |at| at + 1);

    instructions.into_iter().take(end).collect()
}

fn first_slot_target(image: &MainImage, function: usize) -> Option<usize> {
    let code = image.code(function, WRAPPER_DECODE)?;

    until_tail(decode(code, function))
        .iter()
        .find_map(slot_call)
        .and_then(|slot| read_word(image, slot))
}

fn stack_lea_offset(instruction: &Instruction, register: Register) -> Option<usize> {
    (instruction.mnemonic() == Mnemonic::Lea
        && instruction.op0_kind() == OpKind::Register
        && instruction.op0_register() == register
        && instruction.memory_base() == Register::RSP
        && instruction.memory_index() == Register::None)
        .then(|| usize::try_from(instruction.memory_displacement64()).ok())
        .flatten()
}

pub fn raw_vec_cap_offset(body: &[Instruction]) -> Option<usize> {
    for (at, instruction) in body.iter().enumerate() {
        let loads_cap = instruction.mnemonic() == Mnemonic::Mov
            && instruction.op0_kind() == OpKind::Register
            && instruction.op0_register().is_gpr64()
            && instruction.op1_kind() == OpKind::Memory
            && instruction.memory_base() == Register::RDI
            && instruction.memory_index() == Register::None;

        if !loads_cap {
            continue;
        }

        let Some(offset) = usize::try_from(instruction.memory_displacement64()).ok() else {
            continue;
        };

        if !offset.is_multiple_of(WORD) || offset >= RAW_STRING_WORDS * WORD {
            continue;
        }

        let cap_reg = instruction.op0_register();
        let after = body.get(at + 1..)?;

        let tested = after.iter().take(CAP_TEST_WINDOW).position(|next| {
            next.mnemonic() == Mnemonic::Test
                && next.op0_kind() == OpKind::Register
                && next.op0_register() == cap_reg
                && next.op1_kind() == OpKind::Register
                && next.op1_register() == cap_reg
        });

        let Some(tested_at) = tested else {
            continue;
        };

        if after
            .get(tested_at + 1)
            .is_some_and(|branch| branch.mnemonic() == Mnemonic::Je)
        {
            return Some(offset);
        }
    }

    None
}

pub fn into_child_string_layout(
    body: &[Instruction],
    cap_offset_of: impl Fn(usize) -> Option<usize>,
) -> Option<RawStringLayout> {
    if body.last()?.mnemonic() != Mnemonic::Ret {
        return None;
    }

    let smol_at = body
        .iter()
        .position(|instruction| slot_call(instruction).is_some())?;

    let mut out_holders = vec![gpr(Register::RDI)?];
    let mut str_holders = vec![gpr(Register::RSI)?];
    let mut ptr_off = None;
    let mut len_off = None;

    for instruction in &body[..smol_at] {
        if instruction.mnemonic() == Mnemonic::Mov
            && instruction.op0_kind() == OpKind::Register
            && instruction.op1_kind() == OpKind::Memory
            && instruction.memory_index() == Register::None
            && gpr(instruction.memory_base()).is_some_and(|base| str_holders.contains(&base))
            && let Ok(disp) = usize::try_from(instruction.memory_displacement64())
        {
            match instruction.op0_register() {
                Register::RSI => ptr_off = Some(disp),
                Register::RDX => len_off = Some(disp),
                _ => {}
            }
        }

        if let Some((to, from)) = moved_between(instruction) {
            if out_holders.contains(&from) && !out_holders.contains(&to) {
                out_holders.push(to);
            }

            if str_holders.contains(&from) && !str_holders.contains(&to) {
                str_holders.push(to);
            }

            continue;
        }

        let written = clobbered(instruction);

        out_holders.retain(|held| !written.contains(held));
        str_holders.retain(|held| !written.contains(held));
    }

    let call_clobbered = clobbered(&body[smol_at]);

    out_holders.retain(|held| !call_clobbered.contains(held));
    str_holders.retain(|held| !call_clobbered.contains(held));

    let after_smol = &body[smol_at + 1..];
    let drop_at = after_smol.iter().position(|instruction| {
        instruction.mnemonic() == Mnemonic::Call && instruction.op0_kind() == OpKind::NearBranch64
    })?;

    let drop_arg = last_write(&after_smol[..drop_at], Register::RDI)
        .and_then(moved_between)
        .map(|(_, from)| from)?;

    if !str_holders.contains(&drop_arg) {
        return None;
    }

    let cap_off = cap_offset_of(after_smol[drop_at].near_branch_target() as usize)?;
    let tail = &after_smol[drop_at + 1..];

    let writes_text_tag = tail.iter().any(|instruction| {
        instruction.mnemonic() == Mnemonic::Mov
            && instruction.op0_kind() == OpKind::Memory
            && instruction.memory_index() == Register::None
            && instruction.memory_displacement64() == 0
            && instruction.memory_size().size() == 4
            && gpr(instruction.memory_base()).is_some_and(|base| out_holders.contains(&base))
            && matches!(
                instruction.op1_kind(),
                OpKind::Immediate32 | OpKind::Immediate8to32
            )
            && instruction.immediate(1) == 1
    });
    let returns_out = tail.iter().any(|instruction| {
        moved_between(instruction).is_some_and(|(to, from)| to == 0 && out_holders.contains(&from))
    });

    if !writes_text_tag || !returns_out {
        return None;
    }

    let (ptr_off, len_off) = (ptr_off?, len_off?);

    let offsets = [cap_off, ptr_off, len_off];
    let valid = offsets
        .iter()
        .all(|offset| offset.is_multiple_of(WORD) && *offset < RAW_STRING_WORDS * WORD)
        && cap_off != ptr_off
        && cap_off != len_off
        && ptr_off != len_off;

    valid.then_some(RawStringLayout {
        cap_word: cap_off / WORD,
        ptr_word: ptr_off / WORD,
        len_word: len_off / WORD,
    })
}

pub fn child_text_into_child(
    body: &[Instruction],
    slot_target: impl Fn(usize) -> Option<usize>,
    is_code: impl Fn(usize) -> bool,
) -> Option<usize> {
    if body.last()?.mnemonic() != Mnemonic::Ret {
        return None;
    }

    let calls: Vec<(usize, usize)> = body
        .iter()
        .enumerate()
        .filter_map(|(at, instruction)| Some((at, slot_call(instruction)?)))
        .collect();

    let [(first_at, first_slot), (second_at, _)] = calls[..] else {
        return None;
    };

    let out_slot = body[..first_at]
        .iter()
        .rev()
        .find_map(|instruction| stack_lea_offset(instruction, Register::RDI))?;
    let between = &body[first_at + 1..second_at];

    let passes_child = between
        .iter()
        .any(|instruction| stack_lea_offset(instruction, Register::RSI) == Some(out_slot));
    let passes_appender = between.iter().any(|instruction| {
        instruction.mnemonic() == Mnemonic::Lea
            && instruction.op0_kind() == OpKind::Register
            && instruction.op0_register() == Register::RDX
            && instruction.is_ip_rel_memory_operand()
            && is_code(instruction.ip_rel_memory_address() as usize)
    });

    (passes_child && passes_appender)
        .then(|| slot_target(first_slot))
        .flatten()
}

pub fn set_hsla_matches(body: &[Instruction]) -> bool {
    if body.last().map(Instruction::mnemonic) != Some(Mnemonic::Ret) {
        return false;
    }

    let calls: Vec<usize> = body
        .iter()
        .enumerate()
        .filter_map(|(at, instruction)| slot_call(instruction).map(|_| at))
        .collect();

    let [style_at] = calls[..] else {
        return false;
    };
    let after = &body[style_at + 1..];

    let Some(tag_offset) = after.iter().find_map(|instruction| {
        (instruction.mnemonic() == Mnemonic::Mov
            && instruction.op0_kind() == OpKind::Memory
            && instruction.memory_base() == Register::RAX
            && instruction.memory_index() == Register::None
            && instruction.memory_size().size() == 4
            && matches!(
                instruction.op1_kind(),
                OpKind::Immediate32 | OpKind::Immediate8to32
            )
            && instruction.immediate(1) == 1)
            .then(|| instruction.memory_displacement64())
    }) else {
        return false;
    };

    after.iter().any(|instruction| {
        matches!(instruction.mnemonic(), Mnemonic::Movups | Mnemonic::Movaps)
            && instruction.op0_kind() == OpKind::Memory
            && instruction.memory_base() == Register::RAX
            && instruction.memory_index() == Register::None
            && instruction.memory_displacement64() == tag_offset + HSLA_BYTES
            && instruction.op1_kind() == OpKind::Register
            && instruction.op1_register().is_xmm()
    })
}

pub fn text_color_setter(
    body: &[Instruction],
    slot_target: impl Fn(usize) -> Option<usize>,
) -> Option<usize> {
    if body.last()?.mnemonic() != Mnemonic::Ret {
        return None;
    }

    let calls: Vec<(usize, usize)> = body
        .iter()
        .enumerate()
        .filter_map(|(at, instruction)| Some((at, slot_call(instruction)?)))
        .collect();

    let [(first_at, _), (second_at, second_slot)] = calls[..] else {
        return None;
    };

    let hsla_slot = body[..first_at]
        .iter()
        .rev()
        .find_map(|instruction| stack_lea_offset(instruction, Register::RDI))?;
    let between = &body[first_at + 1..second_at];

    let passes_hsla = between
        .iter()
        .any(|instruction| stack_lea_offset(instruction, Register::RSI) == Some(hsla_slot));
    let loads_rdx = between
        .iter()
        .any(|instruction| writes(instruction, Register::RDX));

    (passes_hsla && !loads_rdx)
        .then(|| slot_target(second_slot))
        .flatten()
}

pub fn typography_tail(
    body: &[Instruction],
    slot_target: impl Fn(usize) -> Option<usize>,
) -> Option<usize> {
    let tail = body.last()?;

    if tail.mnemonic() != Mnemonic::Jmp || !tail.is_ip_rel_memory_operand() {
        return None;
    }

    let calls: Vec<usize> = body
        .iter()
        .enumerate()
        .filter_map(|(at, instruction)| slot_call(instruction).map(|_| at))
        .collect();

    let [flag_at] = calls[..] else {
        return None;
    };

    let passes_flag = body[flag_at + 1..].iter().any(|instruction| {
        instruction.mnemonic() == Mnemonic::Movzx
            && instruction.op0_kind() == OpKind::Register
            && instruction.op0_register() == Register::EDX
            && instruction.op1_kind() == OpKind::Register
            && instruction.op1_register() == Register::AL
    });

    passes_flag
        .then(|| slot_target(tail.ip_rel_memory_address() as usize))
        .flatten()
}

pub fn header_colour_load(before_color_call: &[Instruction]) -> Option<(usize, usize, usize)> {
    let window_start = before_color_call.len().saturating_sub(COLOUR_LOAD_WINDOW);
    let window = &before_color_call[window_start..];

    let (colour_rel, base, colour_offset) =
        window
            .iter()
            .enumerate()
            .rev()
            .find_map(|(at, instruction)| {
                let loads_colour = instruction.mnemonic() == Mnemonic::Mov
                    && instruction.op0_kind() == OpKind::Register
                    && instruction.op0_register() == Register::ESI
                    && instruction.op1_kind() == OpKind::Memory
                    && instruction.memory_index() == Register::None
                    && instruction.memory_base() != Register::RSP
                    && instruction.memory_base().is_gpr64();

                loads_colour.then(|| {
                    Some((
                        at,
                        instruction.memory_base(),
                        usize::try_from(instruction.memory_displacement64()).ok()?,
                    ))
                })?
            })?;

    let colour_at = window_start + colour_rel;
    let ctx_start = colour_at.saturating_sub(CTX_LOAD_WINDOW);

    let ctx_window = &before_color_call[ctx_start..colour_at];

    let load = ctx_window
        .iter()
        .rev()
        .find(|instruction| writes(instruction, base))?;

    (is_stack_read(load) && load.op0_register() == base).then(|| {
        (
            load.ip() as usize,
            load.memory_displacement64() as usize,
            colour_offset,
        )
    })
}

fn resolve_raw_vec_cap(image: &MainImage, mut target: usize) -> Option<usize> {
    for _ in 0..=DROP_CHAIN_HOPS {
        let code = image.code(target, DROP_STRING_DECODE)?;
        let body = until_tail(decode(code, target));

        if let Some(cap_offset) = raw_vec_cap_offset(&body) {
            return Some(cap_offset);
        }

        let tail = body.last()?;

        if tail.mnemonic() == Mnemonic::Jmp && tail.is_ip_rel_memory_operand() {
            target = read_word(image, tail.ip_rel_memory_address() as usize)
                .filter(|next| image.is_code(*next))?;
        } else {
            return None;
        }
    }

    None
}

fn child_text_layout(image: &MainImage, candidate: usize) -> Option<RawStringLayout> {
    let slot_target = |slot| read_word(image, slot).filter(|target| image.is_code(*target));
    let body = until_return(decode(
        image.code(candidate, TEXT_HELPER_DECODE)?,
        candidate,
    ));

    let into_child = child_text_into_child(&body, slot_target, |address| image.is_code(address))?;
    let into_body = until_return(decode(
        image.code(into_child, INTO_CHILD_DECODE)?,
        into_child,
    ));

    into_child_string_layout(&into_body, |drop| resolve_raw_vec_cap(image, drop))
}

fn is_text_color_fn(image: &MainImage, candidate: usize) -> bool {
    let slot_target = |slot| read_word(image, slot).filter(|target| image.is_code(*target));
    let Some(code) = image.code(candidate, TEXT_HELPER_DECODE) else {
        return false;
    };
    let body = until_return(decode(code, candidate));

    let Some(set_hsla) = text_color_setter(&body, slot_target) else {
        return false;
    };
    let Some(setter_code) = image.code(set_hsla, TEXT_HELPER_DECODE) else {
        return false;
    };

    set_hsla_matches(&until_return(decode(setter_code, set_hsla)))
}

fn references_typography_table(image: &MainImage, apply_typography: usize) -> bool {
    let Some(code) = image.code(apply_typography, TYPOGRAPHY_BODY_DECODE) else {
        return false;
    };

    decode(code, apply_typography).iter().any(|instruction| {
        if instruction.mnemonic() != Mnemonic::Lea || !instruction.is_ip_rel_memory_operand() {
            return false;
        }

        let table = instruction.ip_rel_memory_address() as usize;
        let Some(first) = read_word(image, table) else {
            return false;
        };
        let Some(bytes) = image.readable(first, HEADING_PREFIX.len()) else {
            return false;
        };

        bytes.starts_with(HEADING_PREFIX) || bytes.starts_with(FONT_PREFIX)
    })
}

fn is_typography_fn(image: &MainImage, candidate: usize) -> bool {
    let slot_target = |slot| read_word(image, slot).filter(|target| image.is_code(*target));
    let Some(code) = image.code(candidate, TEXT_HELPER_DECODE) else {
        return false;
    };
    let body = until_tail(decode(code, candidate));

    let Some(apply) = typography_tail(&body, slot_target) else {
        return false;
    };

    references_typography_table(image, apply)
}

fn is_nowrap_fn(image: &MainImage, candidate: usize) -> bool {
    let Some(code) = image.code(candidate, TEXT_HELPER_DECODE) else {
        return false;
    };
    let body = until_return(decode(code, candidate));

    if body.last().map(Instruction::mnemonic) != Some(Mnemonic::Ret) {
        return false;
    }

    let calls = body
        .iter()
        .filter(|instruction| slot_call(instruction).is_some())
        .count();

    calls == 1 && byte_store(&body).is_some_and(|(_, value)| value == 1)
}

fn header_text_node(
    image: &MainImage,
    before: &[Instruction],
    container_call: usize,
) -> (Option<TextNodeCalls>, Option<HeaderColour>) {
    let slot_target = |slot| read_word(image, slot).filter(|target| image.is_code(*target));
    let calls: Vec<(usize, usize)> = before
        .iter()
        .enumerate()
        .filter_map(|(at, instruction)| Some((at, slot_target(slot_call(instruction)?)?)))
        .collect();

    let Some((child_pos, (_, child_text, string_layout))) = calls
        .iter()
        .enumerate()
        .rev()
        .find_map(|(pos, &(at, target))| {
            let layout = child_text_layout(image, target)?;

            Some((pos, (at, target, layout)))
        })
    else {
        return (None, None);
    };

    let Some((color_pos, (color_at, text_color))) = calls[..child_pos]
        .iter()
        .enumerate()
        .rev()
        .find(|(_, (_, target))| is_text_color_fn(image, *target))
        .map(|(pos, &pair)| (pos, pair))
    else {
        return (None, None);
    };

    let Some((typo_pos, (typo_at, typography))) = calls[..color_pos]
        .iter()
        .enumerate()
        .rev()
        .find(|(_, (_, target))| is_typography_fn(image, *target))
        .map(|(pos, &pair)| (pos, pair))
    else {
        return (None, None);
    };

    let variant_window = &before[typo_at.saturating_sub(VARIANT_SETUP_WINDOW)..typo_at];
    let Some(variant) =
        immediate_into_rsi(variant_window).and_then(|value| u32::try_from(value).ok())
    else {
        return (None, None);
    };

    let nowrap = typo_pos
        .checked_sub(1)
        .map(|prev| calls[prev].1)
        .filter(|&candidate| is_nowrap_fn(image, candidate));

    let header_colour =
        header_colour_load(&before[..color_at]).and_then(|(load_ip, ctx_slot, colour_offset)| {
            let span = container_call.checked_sub(load_ip)?;
            let kept = decode(image.code(load_ip, span)?, load_ip);

            if kept.last()?.next_ip() as usize != container_call {
                return None;
            }

            let adjusted = slot_at_call(&kept[1..], ctx_slot)?;

            Some(HeaderColour {
                ctx_slot: adjusted,
                colour_offset,
            })
        });

    (
        Some(TextNodeCalls {
            typography,
            variant,
            nowrap,
            text_color,
            child_text,
            string_layout,
        }),
        header_colour,
    )
}

fn message_sites(image: &MainImage, new: usize) -> Vec<MessageSite> {
    let probes = image.lea_references(
        &image
            .find_data(NAME_PROBE)
            .into_iter()
            .flat_map(|text| [text, text - 1])
            .collect::<Vec<_>>(),
    );
    let saved = parts::take_lost();
    let inline_styles = image.lea_references(&image.find_data(INLINE_ANCHOR));
    let inline_lost = parts::take_lost();

    for item in saved {
        parts::lose(item);
    }

    let slot_target = |slot| read_word(image, slot);
    let is_name_builder = |builder: usize| {
        image
            .code(builder, NAME_BUILDER_DECODE)
            .is_some_and(|code| {
                calls_into(
                    &decode(code, builder),
                    &probes,
                    NAME_PROBE_WITHIN,
                    slot_target,
                )
            })
    };
    let is_container = |container: usize| {
        image.code(container, CONTAINER_DECODE).is_some_and(|code| {
            calls_into(
                &until_tail(decode(code, container)),
                &inline_styles,
                CSS_SETTER_REACH,
                slot_target,
            )
        })
    };
    let is_item_wrap = |item_wrap: usize| {
        first_slot_target(image, item_wrap)
            .and_then(|wrapper| first_slot_target(image, wrapper))
            .is_some_and(|made_by| behind_thunk(image, made_by) == behind_thunk(image, new))
    };

    let site_at = |lea: usize| {
        let before = decode_up_to(image, lea, HEADER_REACH)?;
        let name_call = before.iter().find(|instruction| {
            slot_call(instruction)
                .and_then(slot_target)
                .is_some_and(is_name_builder)
        })?;
        let before_name = decode_up_to(image, name_call.ip() as usize, SPILL_REACH)?;
        let (spill, message_slot) =
            rdi_spill(&before_name).or_else(|| rdi_stack_load(&before_name))?;

        let after = until_return(decode(image.code(lea, CONTAINER_REACH)?, lea));
        let slot_calls: Vec<(usize, &Instruction)> = after
            .iter()
            .enumerate()
            .filter(|(_, instruction)| slot_call(instruction).is_some())
            .collect();

        if let Some(at) = slot_calls.iter().rposition(|(_, instruction)| {
            slot_call(instruction)
                .and_then(slot_target)
                .is_some_and(is_container)
        }) {
            let call = slot_calls[at].1.ip() as usize;
            let container = slot_call(slot_calls[at].1).and_then(slot_target)?;
            let item_wrap = slot_call(slot_calls.get(at.checked_sub(1)?)?.1)
                .and_then(slot_target)
                .filter(|item_wrap| is_item_wrap(*item_wrap))?;

            let kept = decode(image.code(spill, call - spill)?, spill);
            let argument = items_argument(&kept)?;
            let (text_node, header_colour) = header_text_node(image, &before, call);

            return (kept.last()?.next_ip() as usize == call
                && slot_kept(&kept[1..], message_slot))
            .then_some(MessageSite {
                call,
                container,
                item_wrap,
                message_slot,
                items: HeaderItems::Words { argument },
                text_node,
                header_colour,
            });
        }

        let mut tagged = slot_calls.windows(2).filter_map(|pair| {
            let [(wrap_at, wrap_call), (call_at, container_call)] = pair else {
                return None;
            };
            let item_wrap = slot_call(wrap_call)
                .and_then(slot_target)
                .filter(|item_wrap| is_item_wrap(*item_wrap))?;
            let container = slot_call(container_call).and_then(slot_target)?;
            let call = container_call.ip() as usize;

            let after_wrap = after.get(wrap_at + 1..*call_at)?;

            let items = tagged_container_layout(image, container, new, item_wrap, after_wrap)?;
            let kept = decode(image.code(spill, call - spill)?, spill);

            if kept.last()?.next_ip() as usize != call || !passes_stack_items(&kept) {
                return None;
            }

            let message_slot = slot_at_call(&kept[1..], message_slot)?;
            let (text_node, header_colour) = header_text_node(image, &before, call);

            Some(MessageSite {
                call,
                container,
                item_wrap,
                message_slot,
                items,
                text_node,
                header_colour,
            })
        });

        let only = tagged.next()?;

        tagged.next().is_none().then_some(only)
    };

    let times = image.lea_references(&image.find_data(MESSAGE_TIME));

    let mut sites: Vec<MessageSite> = times.iter().copied().filter_map(site_at).collect();

    sites.sort_unstable_by_key(|site| site.call);
    sites.dedup_by_key(|site| site.call);

    let shared_nowrap = sites
        .iter()
        .find_map(|site| site.text_node.and_then(|text| text.nowrap));

    if let Some(nowrap) = shared_nowrap {
        for site in &mut sites {
            if let Some(text) = site.text_node.as_mut()
                && text.nowrap.is_none()
            {
                text.nowrap = Some(nowrap);
            }
        }
    }

    let calls: Vec<usize> = sites.iter().map(|site| site.call).collect();

    if sites.is_empty() {
        for item in inline_lost {
            parts::lose(item);
        }
    } else {
        for site in &sites {
            if site.text_node.is_none() {
                parts::lose(format!(
                    "the message header's text node at {:#x}",
                    image.offset_of(site.call)
                ));
            } else if let Some(text) = site.text_node {
                debug!(
                    call = format_args!("{:#x}", image.offset_of(site.call)),
                    typography = format_args!("{:#x}", image.offset_of(text.typography)),
                    variant = text.variant,
                    nowrap = ?text.nowrap.map(|address| format!("{:#x}", image.offset_of(address))),
                    text_color = format_args!("{:#x}", image.offset_of(text.text_color)),
                    child_text = format_args!("{:#x}", image.offset_of(text.child_text)),
                    string_layout = ?text.string_layout,
                    header_colour = ?site.header_colour,
                    "resolved message header text node"
                );
            }
        }
    }

    report_unread(image, &times, &calls, "the message header");

    sites
}

pub fn items_argument(before_call: &[Instruction]) -> Option<usize> {
    let held: Vec<usize> = ARGUMENT_REGISTERS
        .iter()
        .enumerate()
        .filter(|(_, register)| {
            let Some(set) = before_call
                .iter()
                .rposition(|instruction| writes(instruction, **register))
            else {
                return false;
            };
            let lea = &before_call[set];

            lea.mnemonic() == Mnemonic::Lea
                && lea.memory_base() == Register::RSP
                && lea.memory_index() == Register::None
                && ITEM_WORDS_STORED.iter().all(|&word| {
                    before_call[set + 1..].iter().any(|instruction| {
                        instruction.mnemonic() == Mnemonic::Mov
                            && instruction.op0_kind() == OpKind::Memory
                            && instruction.memory_base() == **register
                            && instruction.memory_index() == Register::None
                            && instruction.memory_displacement64() == (word * WORD) as u64
                            && instruction.op1_kind() == OpKind::Register
                            && instruction.op1_register().is_gpr64()
                    })
                })
        })
        .map(|(at, _)| at)
        .collect();

    match held[..] {
        [items] => Some(items),
        _ => None,
    }
}

pub fn line_gap(line: &[Instruction], slot_target: impl Fn(usize) -> Option<usize>) -> Option<Gap> {
    line.iter().enumerate().find_map(|(at, spacing)| {
        let spacing = slot_target(slot_call(spacing)?)?;
        let units = spacing_units(&line[..at])?;
        let setter = line
            .get(at + 1..)?
            .iter()
            .take(SETTER_AFTER_SPACING)
            .find_map(slot_call)
            .and_then(&slot_target)?;

        Some(Gap {
            spacing,
            units,
            setter,
        })
    })
}

fn spacing_units(before: &[Instruction]) -> Option<u64> {
    match before {
        [.., push, pop]
            if push.mnemonic() == Mnemonic::Push
                && matches!(
                    push.op0_kind(),
                    OpKind::Immediate8to64 | OpKind::Immediate32to64
                )
                && pop.mnemonic() == Mnemonic::Pop
                && pop.op0_register() == Register::RDI =>
        {
            Some(push.immediate(0))
        }

        [.., moved]
            if moved.mnemonic() == Mnemonic::Mov
                && matches!(moved.op0_register(), Register::EDI | Register::RDI)
                && matches!(
                    moved.op1_kind(),
                    OpKind::Immediate32 | OpKind::Immediate32to64
                ) =>
        {
            Some(moved.immediate(1))
        }

        _ => None,
    }
}

pub fn byte_store(instructions: &[Instruction]) -> Option<(u64, u64)> {
    instructions.iter().find_map(|instruction| {
        (instruction.mnemonic() == Mnemonic::Mov
            && instruction.op0_kind() == OpKind::Memory
            && instruction.memory_index() == Register::None
            && instruction.op1_kind() == OpKind::Immediate8)
            .then(|| {
                (
                    instruction.memory_displacement64(),
                    instruction.immediate(1),
                )
            })
    })
}

pub fn stored_by(image: &MainImage, setter: usize) -> Option<(u64, u64)> {
    byte_store(&decode(image.code(setter, STORE_DECODE)?, setter))
}

fn row_setters(
    image: &MainImage,
    site: &Site,
    wanted: [usize; ROW_SETTERS],
) -> Option<[usize; ROW_SETTERS]> {
    let mut found = [0; ROW_SETTERS];

    for (slot, wanted) in found.iter_mut().zip(wanted) {
        let store = stored_by(image, wanted)?;

        *slot = site
            .line
            .iter()
            .flatten()
            .copied()
            .find(|setter| stored_by(image, *setter) == Some(store))?;
    }

    Some(found)
}

fn filled<T: Copy, const N: usize>(found: Vec<T>) -> Option<[Option<T>; N]> {
    if found.len() > N {
        return None;
    }

    let mut kept = [None; N];

    for (slot, item) in kept.iter_mut().zip(found) {
        *slot = Some(item);
    }

    Some(kept)
}

pub fn publish(kit: Kit) {
    let _ = KIT.set(kit);
}

pub fn resolve(
    image: &MainImage,
    button: Option<ButtonKit>,
    theme_names: Option<&ThemeNames>,
) -> Option<Kit> {
    let names = icon_names(image).part("names")?;
    let crown = icon_index(names, CROWN_ICON).part("crown")?;

    let sites = filled(row_sites(image, crown)).part("sites")?;
    let messages = sites[0].map_or([None; MESSAGE_SITES], |site| {
        filled(message_sites(image, site.crown.new)).unwrap_or_default()
    });

    let row = button.zip(sites[0]).and_then(|(button, site)| {
        row_setters(image, &site, [button.centring[0], button.centring[1]])
    });

    Some(Kit {
        row,
        icons: PLATFORM_ICONS.map(|name| icon_index(names, name)),
        colours: STATUS_TOKENS.map(|token| theme_colours::field_offset(theme_names, token)),
        muted_colour: theme_colours::field_offset(theme_names, MUTED_TOKEN),
        sites,
        messages,
    })
}

impl UiScale {
    pub fn read(self) -> f32 {
        function::<ScaleFn>(self.read)(self.key)
    }
}

impl CrownCalls {
    fn ui_scale(&self) -> UiScale {
        UiScale {
            read: self.scale,
            key: self.scale_key,
        }
    }
}

pub fn ui_scale(kit: &Kit) -> Option<UiScale> {
    kit.sites
        .iter()
        .flatten()
        .next()
        .map(|site| site.crown.ui_scale())
}

pub fn new_node(kit: &Kit) -> Option<usize> {
    kit.sites[0].map(|site| site.crown.new)
}

pub fn row_setters_of(kit: &Kit) -> Option<[usize; ROW_SETTERS]> {
    kit.row
}

pub fn remember_theme_colours(theme: *const u8) {
    if let Some(kit) = KIT.get() {
        remember_colours(theme_colours_of(kit, theme));
        remember_muted_colour(muted_colour_of(kit, theme));
    }
}

fn muted_colour_of(kit: &Kit, theme: *const u8) -> Option<u32> {
    let field = kit.muted_colour.filter(|_| !theme.is_null())?;

    Some(unsafe { theme.add(field).cast::<u32>().read_unaligned() })
}

pub fn append_platform_row(parent: u64, platforms: u8) -> u64 {
    let Some(kit) = KIT.get() else {
        return parent;
    };
    let Some(member) = kit.sites[0] else {
        return parent;
    };

    let calls = &member.crown;
    let new = function::<NewFn>(calls.new);
    let append = function::<AppendFn>(calls.append);

    let icons = kit
        .row
        .into_iter()
        .flatten()
        .fold(new(), |row, setter| function::<NodeFn>(setter)(row));
    let icons = member.gap.map_or(icons, |gap| {
        let pixels = function::<SpacingFn>(gap.spacing)(gap.units);

        function::<GapFn>(gap.setter)(icons, pixels)
    });
    let icons = append(icons, new());
    let icons = append_icons(kit, &member, icons, platforms);

    append(parent, icons)
}

fn theme_colours_of(kit: &Kit, theme: *const u8) -> [Option<u32>; STATUS_COUNT] {
    kit.colours.map(|field| {
        let field = field.filter(|_| !theme.is_null())?;

        Some(unsafe { theme.add(field).cast::<u32>().read_unaligned() })
    })
}

fn append_icons(kit: &Kit, site: &Site, node: u64, platforms: u8) -> u64 {
    let calls = &site.crown;
    let size = calls.ui_scale().read() * site.factor;

    statuses(platforms).fold(node, |parent, (platform, status)| {
        let Some(icon) = kit.icons[platform] else {
            return parent;
        };

        let spec = calls.spec.filled(size, status_colour(status), icon);

        let child = function::<NewFn>(calls.new)();
        let child = function::<NodeFn>(calls.style)(child);
        let child = function::<SetFn>(calls.set)(child, calls.set_value);
        let child = function::<IconFn>(calls.icon)(child, spec.0.as_ptr());

        function::<AppendFn>(calls.append)(parent, child)
    })
}

fn site_of(kit: &Kit, returned_to: usize) -> Option<&Site> {
    kit.sites
        .iter()
        .flatten()
        .find(|site| site.call + CALL_LEN == returned_to)
}

fn decorate(kit: &Kit, site: &Site, node: u64, theme: *const u8, frame: *const u8) -> u64 {
    remember_colours(theme_colours_of(kit, theme));
    remember_muted_colour(muted_colour_of(kit, theme));

    let user = unsafe { frame.add(site.id_slot).cast::<u64>().read_unaligned() };

    match platforms_in_member_list(user) {
        0 => node,
        platforms => append_icons(kit, site, node, platforms),
    }
}

fn header_muted_colour(site: &MessageSite, frame: *const u8) -> u32 {
    if let Some(header_colour) = site.header_colour {
        let context = unsafe {
            frame
                .add(header_colour.ctx_slot)
                .cast::<*const u8>()
                .read_unaligned()
        };

        if !context.is_null() {
            return unsafe {
                context
                    .add(header_colour.colour_offset)
                    .cast::<u32>()
                    .read_unaligned()
            };
        }
    }

    muted_colour()
}

fn latency_node(calls: &CrownCalls, text: &TextNodeCalls, colour: u32, label: &str) -> u64 {
    let node = function::<NewFn>(calls.new)();
    let node = text
        .nowrap
        .map_or(node, |nowrap| function::<NodeFn>(nowrap)(node));
    let node = function::<TypographyFn>(text.typography)(node, text.variant);
    let node = function::<TextColorFn>(text.text_color)(node, colour);

    let mut raw = [0_usize; RAW_STRING_WORDS];

    raw[text.string_layout.cap_word] = 0;
    raw[text.string_layout.ptr_word] = label.as_ptr() as usize;
    raw[text.string_layout.len_word] = label.len();

    function::<ChildTextFn>(text.child_text)(node, raw.as_mut_ptr())
}

fn icon_item(kit: &Kit, site: &MessageSite, first: u64, frame: *const u8) -> Option<u64> {
    let member = kit.sites[0]?;
    let message = unsafe { frame.add(site.message_slot).cast::<u64>().read_unaligned() };

    let platforms = if shows(Place::Messages) {
        platforms_of_author(message)
    } else {
        0
    };
    let latency = site
        .text_node
        .and_then(|text| Some((text, latency_of(message)?)));

    if platforms == 0 && latency.is_none() {
        return None;
    }

    let calls = &member.crown;
    let new = function::<NewFn>(calls.new);
    let append = function::<AppendFn>(calls.append);

    let row = kit
        .row
        .into_iter()
        .flatten()
        .fold(new(), |row, setter| function::<NodeFn>(setter)(row));
    let row = member.gap.map_or(row, |gap| {
        let pixels = function::<SpacingFn>(gap.spacing)(gap.units);

        function::<GapFn>(gap.setter)(row, pixels)
    });
    let row = append(row, new());
    let row = if platforms != 0 {
        append_icons(kit, &member, row, platforms)
    } else {
        row
    };
    let row = if let Some((text, millis)) = latency {
        let label = format_latency(millis);
        let colour = header_muted_colour(site, frame);

        append(row, latency_node(calls, &text, colour, &label))
    } else {
        row
    };
    let row = append(row, new());

    let item = function::<NodeFn>(site.item_wrap)(row);
    let item = kit
        .row
        .map_or(item, |[_, centre]| function::<NodeFn>(centre)(item));

    Some(match first {
        0 => item,
        tag => append(item, tag),
    })
}

frame_entry!(crown_entry, ["mov rdx, [rsp]"], rcx, crown_detour);

extern "C-unwind" fn crown_detour(
    node: u64,
    crown: *const u8,
    returned_to: usize,
    frame: *const u8,
) -> u64 {
    let Some(kit) = KIT.get() else {
        return node;
    };
    let Some(site) = site_of(kit, returned_to) else {
        return node;
    };

    let theme = unsafe {
        crown
            .add(site.crown.theme_at)
            .cast::<*const u8>()
            .read_unaligned()
    };
    let node = function::<BuilderFn>(site.builder)(node, crown);

    catch_unwind(AssertUnwindSafe(|| decorate(kit, site, node, theme, frame))).unwrap_or(node)
}

frame_entry!(container_entry, ["mov r8, [rsp]"], r9, container_detour);

extern "C-unwind" fn container_detour(
    first: u64,
    second: u64,
    third: u64,
    fourth: u64,
    returned_to: usize,
    frame: *const u8,
) -> u64 {
    let mut arguments = [first, second, third, fourth];

    let Some(kit) = KIT.get() else {
        return third;
    };
    let Some(site) = kit
        .messages
        .iter()
        .flatten()
        .find(|site| site.call + CALL_LEN == returned_to)
    else {
        return third;
    };
    let HeaderItems::Words { argument } = site.items else {
        return third;
    };
    let container = function::<ContainerFn>(site.container);

    let items = arguments[argument] as *const u64;
    let mut replaced = [0_u64; ITEMS_READ];

    unsafe { std::ptr::copy_nonoverlapping(items, replaced.as_mut_ptr(), ITEMS_READ) };

    if let Ok(Some(first)) = catch_unwind(AssertUnwindSafe(|| {
        icon_item(kit, site, replaced[0], frame)
    })) {
        replaced[0] = first;
        arguments[argument] = replaced.as_ptr() as u64;
    }

    let [first, second, third, fourth] = arguments;

    container(first, second, third, fourth)
}

#[unsafe(naked)]
extern "C" fn tagged_container_entry<const INDEX: usize>() {
    std::arch::naked_asm!(
        "lea rax, [rsp + 8]",
        "movq xmm1, rax",
        "jmp {detour}",
        detour = sym tagged_container_detour::<INDEX>,
    )
}

#[allow(clippy::too_many_arguments)]
extern "C-unwind" fn tagged_container_detour<const INDEX: usize>(
    first: u64,
    second: u64,
    third: u64,
    fourth: u64,
    fifth: u64,
    sixth: u64,
    float: f32,
    frame_bits: f64,
    items: *const u8,
) -> u64 {
    let Some(kit) = KIT.get() else {
        return fourth;
    };
    let Some(site) = kit.messages[INDEX] else {
        return fourth;
    };
    let HeaderItems::Tagged {
        count,
        node_tag,
        none_tag,
        node_at,
    } = site.items
    else {
        return fourth;
    };
    let container = function::<TaggedContainerFn>(site.container);
    let frame = frame_bits.to_bits() as *const u8;

    let bytes = count * TAGGED_ITEM_BYTES;
    let mut replaced = TaggedItems([0; ITEMS_READ * TAGGED_ITEM_BYTES]);

    unsafe { std::ptr::copy_nonoverlapping(items, replaced.0.as_mut_ptr(), bytes) };

    let tag = u32::from_le_bytes(replaced.0[..4].try_into().unwrap());
    let existing = if tag == none_tag {
        Some(0)
    } else if tag == node_tag {
        Some(u64::from_le_bytes(
            replaced.0[node_at..node_at + WORD].try_into().unwrap(),
        ))
    } else {
        None
    };

    let items = if let Some(existing) = existing
        && let Ok(Some(wrapped)) =
            catch_unwind(AssertUnwindSafe(|| icon_item(kit, &site, existing, frame)))
    {
        replaced.0[..TAGGED_ITEM_BYTES].fill(0);
        replaced.0[..4].copy_from_slice(&node_tag.to_le_bytes());
        replaced.0[node_at..node_at + WORD].copy_from_slice(&wrapped.to_le_bytes());

        replaced.0.as_ptr()
    } else {
        items
    };

    container(first, second, third, fourth, fifth, sixth, float, items)
}

fn missing_place(index: usize) -> Located {
    if index == 0 {
        Located::NotFound
    } else {
        Located::NotInThisBuild
    }
}

fn report_unread(image: &MainImage, anchors: &[usize], calls: &[usize], place: &str) {
    for function in image.functions_holding(anchors) {
        if !calls.iter().any(|call| function.contains(call)) {
            parts::lose(format!(
                "{place} in the function at {:#x}",
                image.offset_of(function.start)
            ));
        }
    }
}

pub struct PlatformIcons<const INDEX: usize>;

impl<const INDEX: usize> Hook for PlatformIcons<INDEX> {
    fn id(&self) -> &'static str {
        [
            "member-list-platforms",
            "member-list-platforms-2",
            "member-list-platforms-3",
            "member-list-platforms-4",
            "member-list-platforms-5",
            "member-list-platforms-6",
        ][INDEX]
    }

    fn summary(&self) -> &'static str {
        if INDEX == 0 {
            "draws people's platforms as icons after their name in the member list (Platform \
             Indicators)"
        } else {
            "the same for another of the member list's row builders (Platform Indicators)"
        }
    }

    fn requires(&self) -> &'static [Need] {
        if INDEX == 0 {
            &[Need::Kit(KitId::PlatformIcons)]
        } else {
            &[]
        }
    }

    fn locate(&self, _image: &MainImage, kits: &Kits, _found: &mut Found) -> Located {
        kits.platform_icons
            .and_then(|kit| kit.sites[INDEX])
            .map_or(missing_place(INDEX), |site| Located::At(site.call))
    }

    unsafe fn install(
        &self,
        target: *mut u8,
        _kits: &Kits,
        _found: &Found,
    ) -> Result<InlineHook, HookError> {
        if !matches!(KIT.get(), Some(kit) if kit.sites[INDEX].is_some()) {
            return Err(HookError::Unresolved { ip: target as u64 });
        }

        let installed = unsafe { InlineHook::redirect_call(target, crown_entry as *const u8) }?;

        refresh_in_background();

        Ok(installed)
    }
}

pub struct MessagePlatforms<const INDEX: usize>;

impl<const INDEX: usize> Hook for MessagePlatforms<INDEX> {
    fn id(&self) -> &'static str {
        [
            "message-platforms",
            "message-platforms-2",
            "message-platforms-3",
            "message-platforms-4",
        ][INDEX]
    }

    fn summary(&self) -> &'static str {
        if INDEX == 0 {
            "draws the author's platforms and latency mark after their name on messages (Platform \
             Indicators, Message Latency)"
        } else {
            "the same for another of the message header's builders (Platform Indicators, Message \
             Latency)"
        }
    }

    fn requires(&self) -> &'static [Need] {
        if INDEX == 0 {
            &[Need::Kit(KitId::PlatformIcons)]
        } else {
            &[]
        }
    }

    fn locate(&self, _image: &MainImage, kits: &Kits, _found: &mut Found) -> Located {
        kits.platform_icons
            .and_then(|kit| kit.messages[INDEX])
            .map_or(missing_place(INDEX), |site| Located::At(site.call))
    }

    unsafe fn install(
        &self,
        target: *mut u8,
        _kits: &Kits,
        _found: &Found,
    ) -> Result<InlineHook, HookError> {
        let Some(site) = KIT.get().and_then(|kit| kit.messages[INDEX]) else {
            return Err(HookError::Unresolved { ip: target as u64 });
        };

        let entry = match site.items {
            HeaderItems::Words { .. } => container_entry as *const u8,

            HeaderItems::Tagged { .. } => [
                tagged_container_entry::<0> as *const u8,
                tagged_container_entry::<1> as *const u8,
                tagged_container_entry::<2> as *const u8,
                tagged_container_entry::<3> as *const u8,
            ][INDEX],
        };
        let installed = unsafe { InlineHook::redirect_call(target, entry) }?;

        refresh_in_background();
        plugin_switches::refresh_in_background();

        Ok(installed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BUILDER_AT: usize = 0x0f3e_cb31;
    const ROW_READ_AT: usize = 0x0f3e_2cb5;
    const CROWN: u16 = 156;

    fn bytes(hex: &str) -> Vec<u8> {
        (0..hex.len())
            .step_by(2)
            .map(|at| u8::from_str_radix(&hex[at..at + 2], 16).unwrap())
            .collect()
    }

    fn builder() -> Vec<Instruction> {
        let code = bytes(concat!(
            "55415741564154534883ec604989fe803eff0f843d0100004c8b6618488d5c24484c8973f80f1006",
            "0f1103488b4610488943104c89742438ff15315766094889c7ff15905766096a1c5e4889c7ff15cc",
            "5766094989c748890424488d7c24104889dee8ce5870fb488d7424104c89ffff15b25766094989c7",
            "4889442408488d7c24104889dee8ab5870fb488d7424104c89ffff157f5a66094989c74889042448",
            "8d7c24104889dee8895870fb488d7424104c89ffff15955966094989c74889442408e88ede8afbf3",
            "0f5905407051f2488d742410836614004883660c00418b8424fc050000c70606000000f30f114604",
            "894608c746189c0000014c89ffff150c5766094c89f74889c6ff15985666094989c64889042440b5",
            "01ff15505666094889c7ff152f596609488b4b10488d74241048894e100f10030f290631ed4889c7",
            "ff15d15666094c89f74889c6ff15555666094989c64c89f04883c4605b415c415e415f5dc3",
        ));

        until_return(decode(&code, BUILDER_AT))
    }

    #[test]
    fn the_crown_builder_gives_the_icon_calls_and_the_spec() {
        let calls = crown_calls(&builder(), CROWN).unwrap();

        assert_eq!(
            (calls.new, calls.style, calls.set),
            (0x18a5_22a0, 0x18a5_2308, 0x18a5_2350)
        );
        assert_eq!(calls.set_value, 0x1c);
        assert_eq!((calls.scale, calls.factor_at), (0x0ac9_aa86, 0x0190_3c40));
        assert_eq!((calls.icon, calls.append), (0x18a5_2340, 0x18a5_22d8));
        assert_eq!(
            (
                calls.spec.len,
                calls.spec.size_at,
                calls.spec.colour_at,
                calls.spec.icon_at
            ),
            (0x1c, 4, 8, 0x18)
        );
        assert_eq!(calls.spec.template[..4], 6_u32.to_le_bytes());
        assert_eq!(
            calls.spec.template[0x18..0x1c],
            0x0100_009c_u32.to_le_bytes()
        );
    }

    #[test]
    fn the_crown_builder_of_2_0_101652_reads_its_scale_through_a_thread_local() {
        const AT: usize = 0x0d62_d466;

        let code = bytes(concat!(
            "55415741564154534881ec800000004889fb803eff0f84ad0100004c8b661848895c24380f10060f",
            "11442440488b4610488944245048895c2458ff15ba92820c4889c7ff158193820c4889c7be1c0000",
            "00ff15bb93820c4989c74c8d742440488944243041803e190f846d010000498b4610488944241041",
            "0f10060f290424488b442410488d742460488946100f2804240f29064c89ffff157d93820c4989c7",
            "4889442428807c2440190f843c010000498b46104889442410410f10060f290424488b442410488d",
            "742460488946100f2804240f29064c89ffff155b95820c4989c74889442430807c2440190f840b01",
            "0000498b46104889442410410f10060f290424488b442410488d742460488946100f2804240f2906",
            "4c89ffff15b994820c4989c74889442428488d3da238db0bff15fcf0760cf30f59052c3a1af44889",
            "e6c746140000000048c7460c00000000418b8424fc050000c70606000000f30f114604894608c746",
            "189c0000014c89ffff158c92820c4889df4889c6ff15e091820c4889c3488944246040b501ff1567",
            "91820c4889c7ff154694820c498b4e104889e648894e10410f10060f290631ed4889c7ff15519282",
            "0c4889df4889c6ff159d91820c4889c34889d84881c4800000005b415c415e415f5dc3",
        ));

        let calls = crown_calls(&until_return(decode(&code, AT)), CROWN).unwrap();

        assert_eq!(
            (calls.new, calls.style, calls.set, calls.set_value),
            (0x19e5_6760, 0x19e5_6830, 0x19e5_6878, 0x1c)
        );
        assert_eq!(
            (calls.scale, calls.scale_in_slot, calls.scale_key),
            (0x19d9_c698, true, 0x193e_0e38)
        );
        assert_eq!(calls.factor_at, 0x017d_0fd0);
        assert_eq!(calls.theme_at, 0x18);
        assert_eq!((calls.icon, calls.append), (0x19e5_6868, 0x19e5_67c8));
        assert_eq!(
            (
                calls.spec.len,
                calls.spec.size_at,
                calls.spec.colour_at,
                calls.spec.icon_at
            ),
            (0x1c, 4, 8, 0x18)
        );
    }

    #[test]
    fn the_theme_is_the_word_of_the_argument_the_colour_is_read_through() {
        let calls = crown_calls(&builder(), CROWN).unwrap();

        assert_eq!(calls.theme_at, 0x18);
        assert!(!calls.scale_in_slot);
        assert_eq!(calls.scale_key, 0);
    }

    #[test]
    fn another_icon_is_not_the_crown() {
        assert_eq!(crown_calls(&builder(), CROWN + 1), None);
    }

    #[test]
    fn a_filled_spec_carries_size_colour_and_icon() {
        let spec = crown_calls(&builder(), CROWN).unwrap().spec;

        let filled = spec.filled(14.0, 0x23a5_5aff, 537);

        assert_eq!(filled.0[4..8], 14.0_f32.to_le_bytes());
        assert_eq!(filled.0[8..12], 0x23a5_5aff_u32.to_le_bytes());
        assert_eq!(filled.0[0x18..0x1c], [0x19, 0x02, 0x00, 0x01]);
        assert_eq!(filled.0[0x0c..0x18], [0; 12]);
    }

    #[test]
    fn the_row_id_comes_from_the_read_before_its_format() {
        let code = bytes(concat!(
            "488b4424304889842420050000488d9424500200004c89324c8b3d747e51094c897a08488dac24",
            "9400000048896a104c8b2d358e52094c896a18",
        ));
        let lea = ROW_READ_AT + code.len();

        assert_eq!(id_slot(&decode(&code, ROW_READ_AT), lea), Some(0x30));
        assert_eq!(id_slot(&decode(&code, ROW_READ_AT), lea + 1), None);
    }

    #[test]
    fn the_crown_call_is_taken_only_while_the_id_stays_put() {
        let calls = |code: &str| decode(&bytes(code), 0x1000);
        let crown_slot = 0x100c + 0x100;

        let clean = calls("6a0a594889c7ff1500010000");
        let overwritten = calls("48894424304889c7ff1500010000");
        let pushed = calls("6a0aff15fc000000");

        assert_eq!(
            crown_call(&clean, 0x30, |slot| slot == crown_slot),
            Some(0x1006)
        );
        assert_eq!(crown_call(&overwritten, 0x30, |_| true), None);
        assert_eq!(crown_call(&pushed, 0x30, |_| true), None);
    }

    #[test]
    fn the_name_line_gap_is_the_spacing_handed_to_the_setter_after_it() {
        const AT: usize = 0x0f3e_37af;
        const SPACING_SLOT: usize = 0x188e_f2c8;
        const GAP_SLOT: usize = 0x18a5_23e0;

        let code = bytes("6a045fff1510bb5009488bbc2450020000ff151aec6609");

        let gap = line_gap(&decode(&code, AT), |slot| match slot {
            SPACING_SLOT => Some(0x13f4_bf17),
            GAP_SLOT => Some(0x1049_62ae),
            _ => None,
        });

        assert_eq!(
            gap,
            Some(Gap {
                spacing: 0x13f4_bf17,
                units: 4,
                setter: 0x1049_62ae,
            })
        );
    }

    #[test]
    fn the_name_line_gap_may_set_its_units_with_a_move() {
        const AT: usize = 0x0d62_2320;
        const SPACING_SLOT: usize = 0x19d9_dca8;
        const GAP_SLOT: usize = 0x19e5_6910;

        let code = bytes("bf04000000ff157db9770c488bbc24a0000000ff15d745830c");

        let gap = line_gap(&decode(&code, AT), |slot| match slot {
            SPACING_SLOT => Some(0x14cf_c38f),
            GAP_SLOT => Some(0x10ec_d768),
            _ => None,
        });

        assert_eq!(
            gap,
            Some(Gap {
                spacing: 0x14cf_c38f,
                units: 4,
                setter: 0x10ec_d768,
            })
        );
    }

    #[test]
    fn the_items_are_the_argument_pointing_at_three_stored_words() {
        let first = bytes(concat!(
            "488b542440488d8c24d0000000488911488b5424704889510848894110488b742428488b54241848",
            "8d7c2464",
        ));
        let second = bytes(concat!(
            "488b742470488d8c2470030000488931488bb424900000004889710848894110488951188b442454",
            "488dbc24b0000000894708488b44244c488907488bb42488000000488b542468",
        ));
        let none = bytes("488d8c24d0000000488911");

        assert_eq!(items_argument(&decode(&first, 0x0f60_507a)), Some(3));
        assert_eq!(items_argument(&decode(&second, 0x0f60_671e)), Some(3));
        assert_eq!(items_argument(&decode(&none, 0x1000)), None);
    }

    #[test]
    fn the_message_id_is_the_header_argument_spilled_before_the_name_builder() {
        const AT: usize = 0x0f5a_5bc8;

        let code = bytes(concat!(
            "4d89cb4c89c08974242c4989ff488bb424700200004889b42488000000488b9c24480200004c8b",
            "8424300200004c8b8c24680200004c8b94247802000048897c24184c899c24900000004c899c24",
            "980000004889d64889ca4889c1ffb424600200004152",
        ));

        assert_eq!(rdi_spill(&decode(&code, AT)), Some((0x0f5a_5c05, 0x18)));
    }

    #[test]
    fn the_message_id_is_followed_through_the_register_it_was_copied_to() {
        const AT: usize = 0x0f5a_7ddf;

        let copied = bytes("4989ff48897c24084c89d7f3a44c89ff");
        let lost = bytes("4989ff48897c24084c89d7f3a4");
        let after_another = bytes("4889c7c3cc4989ff48897c24084c89ff");
        let after_a_call = bytes("ff15000000004989ff48897c24084c89ff");
        let defined_after = bytes("48897c2408bf010000004989ff4c89ff");

        assert_eq!(rdi_spill(&decode(&copied, AT)), Some((AT + 3, 8)));
        assert_eq!(rdi_spill(&decode(&lost, AT)), None);
        assert_eq!(rdi_spill(&decode(&after_another, AT)), Some((AT + 8, 8)));
        assert_eq!(rdi_spill(&decode(&after_a_call, AT)), Some((AT + 9, 8)));
        assert_eq!(rdi_spill(&decode(&defined_after, AT)), None);
    }

    #[test]
    fn the_message_id_counts_only_while_the_stack_comes_back_and_its_slot_is_untouched() {
        let calls = |code: &str| decode(&bytes(code), 0x1000);

        let balanced = calls("ffb4246002000041526a045fff15000100004883c410");
        let left_pushed = calls("4152");
        let overwritten = calls("4152488944242058");
        let moved = calls("4889c4");

        assert!(slot_kept(&balanced, 0x18));
        assert!(!slot_kept(&left_pushed, 0x18));
        assert!(!slot_kept(&overwritten, 0x18));
        assert!(!slot_kept(&moved, 0x18));
    }

    #[test]
    fn a_name_builder_is_known_by_what_it_calls_directly_or_through_a_slot() {
        let direct = decode(&bytes("e800000000"), 0x1000);
        let through_slot = decode(&bytes("ff1500010000"), 0x1000);
        let slot_holds = |slot| (slot == 0x1106).then_some(0x2000);

        assert!(calls_into(&direct, &[0x1010], 0x40, slot_holds));
        assert!(!calls_into(&direct, &[0x1050], 0x40, slot_holds));
        assert!(calls_into(&through_slot, &[0x2020], 0x40, slot_holds));
        assert!(!calls_into(&through_slot, &[0x1010], 0x40, |_| None));
    }

    #[test]
    fn a_reloaded_message_id_gives_its_slot_and_adjusts_for_stack_pushes() {
        let direct = decode(&bytes("488b7c24484883ec084157"), 0x1000);
        let via_copy = decode(&bytes("488b5c24384889df"), 0x1000);
        let overwritten = decode(&bytes("488b7c2448bf01000000"), 0x1000);
        let after_call = decode(&bytes("488b7c2448ff1500000000"), 0x1000);

        assert_eq!(rdi_stack_load(&direct), Some((0x1000, 0x48)));
        assert_eq!(rdi_stack_load(&via_copy), Some((0x1000, 0x38)));
        assert_eq!(rdi_stack_load(&overwritten), None);
        assert_eq!(rdi_stack_load(&after_call), None);

        let pushed = decode(&bytes("4883ec084157"), 0x1000);
        let clobbered = decode(&bytes("4883ec0848894424504157"), 0x1000);

        assert_eq!(slot_at_call(&pushed, 0x48), Some(0x58));
        assert_eq!(slot_at_call(&clobbered, 0x48), None);
    }

    #[test]
    fn a_tagged_container_copies_contiguous_sixteen_byte_items_from_stack_arg_one() {
        let three = decode(
            &bytes(concat!(
                "488b8c2420010000",
                "0f1001",
                "0f104910",
                "0f105120",
            )),
            0x1000,
        );
        let gap = decode(
            &bytes(concat!(
                "488b8c2420010000",
                "0f1001",
                "0f104910",
                "0f105130",
            )),
            0x1000,
        );
        let wrong_arg = decode(&bytes("488b8c24280100000f10010f1049100f105120"), 0x1000);

        assert_eq!(tagged_items_copied(&three, 0x120), Some((3, 3)));
        assert_eq!(tagged_items_copied(&gap, 0x120), None);
        assert_eq!(tagged_items_copied(&wrong_arg, 0x120), None);
    }

    #[test]
    fn the_item_consumer_and_helper_give_the_tags_and_node_offset() {
        let consumer = decode(&bytes("83fe02750a4883c2104839c17410ebea83feff7405"), 0x1000);
        let no_sentinel = decode(&bytes("83fe02750a4883c210"), 0x1000);

        assert_eq!(consumer_none_tag(&consumer), Some(2));
        assert_eq!(consumer_none_tag(&no_sentinel), None);

        let helper = decode(&bytes("50833f01750858ff2500010000488b470859c3"), 0x1000);
        let wrap_slot = 0x100d + 0x100;
        let slot_holds = |slot| (slot == wrap_slot).then_some(0x2000);

        assert_eq!(
            item_helper_layout(&helper, slot_holds, 0x2000),
            Some((1, 8))
        );
        assert_eq!(item_helper_layout(&helper, slot_holds, 0x3000), None);
    }

    #[test]
    fn the_header_caller_sets_the_node_tag_and_passes_items_on_the_stack() {
        let after_wrap = decode(
            &bytes(concat!(
                "31c9eb05b902000000",
                "898c2450010000",
                "4889842458010000",
            )),
            0x1000,
        );
        let missing_node_store = decode(&bytes("31c9eb05b902000000898c2450010000"), 0x1000);

        assert_eq!(caller_node_tag(&after_wrap, 2, 8), Some(0));
        assert_eq!(caller_node_tag(&after_wrap, 0, 8), None);
        assert_eq!(caller_node_tag(&missing_node_store, 2, 8), None);

        let via_push = decode(&bytes("4c8dbc24300100004157"), 0x1000);
        let via_store = decode(&bytes("488d84243001000048890424"), 0x1000);
        let not_stack = decode(&bytes("4c8d3d300100004157"), 0x1000);

        assert!(passes_stack_items(&via_push));
        assert!(passes_stack_items(&via_store));
        assert!(!passes_stack_items(&not_stack));
    }

    #[test]
    fn the_tagged_container_uses_xmm0_and_leaves_xmm1_free() {
        let clean = decode(&bytes("f30f1144241cf30f104c2408f30f59c8c3"), 0x1000);
        let reads_xmm1 = decode(&bytes("f30f1144241cf30f114c2408c3"), 0x1000);
        let no_xmm0 = decode(&bytes("f30f104c2408c3"), 0x1000);

        assert!(stores_xmm0_and_leaves_xmm1(&clean));
        assert!(!stores_xmm0_and_leaves_xmm1(&reads_xmm1));
        assert!(!stores_xmm0_and_leaves_xmm1(&no_xmm0));
    }

    #[test]
    fn raw_vec_drop_and_into_child_verify_string_layout() {
        let raw_vec_drop = decode(
            &bytes(concat!(
                "488d4424f0",
                "4885d2741c",
                "488b0f",
                "4885c97414",
                "c3",
            )),
            0x1000,
        );

        assert_eq!(raw_vec_cap_offset(&raw_vec_drop), Some(0));

        let into_child = decode(
            &bytes(concat!(
                "4156534883ec38",
                "4989f64889fb",
                "488b7608498b5610",
                "4889e7ff1500010000",
                "4c89f7e800020000",
                "c70301000000",
                "4889d84883c4385b415ec3",
            )),
            0x2000,
        );
        let drop_target = 0x2000 + 38 + 0x200;

        assert_eq!(
            into_child_string_layout(&into_child, |target| {
                (target == drop_target).then_some(0)
            }),
            Some(RawStringLayout {
                cap_word: 0,
                ptr_word: 1,
                len_word: 2,
            })
        );
        assert_eq!(into_child_string_layout(&into_child, |_| Some(8)), None);
        assert_eq!(into_child_string_layout(&into_child, |_| None), None);
    }

    #[test]
    fn child_text_text_color_typography_and_header_colour_decode_from_code() {
        let child_text = decode(
            &bytes(concat!(
                "534883ec30",
                "4889fb48897c2408",
                "488d7c2410ff1500010000",
                "488d1500020000",
                "488d7424104889dfff1500030000",
                "4883c4305bc3",
            )),
            0x3000,
        );
        let into_slot = 0x3000 + 24;

        assert_eq!(
            child_text_into_child(
                &child_text,
                |slot| (slot == into_slot + 0x100).then_some(0x9000),
                |_| true
            ),
            Some(0x9000)
        );
        assert_eq!(
            child_text_into_child(&child_text, |_| Some(0x9000), |_| false),
            None
        );

        let text_color = decode(
            &bytes(concat!(
                "534883ec20",
                "4889fb48897c2408",
                "488d7c2410ff1500010000",
                "488d7424104889dfff1500020000",
                "4883c4205bc3",
            )),
            0x4000,
        );
        let set_slot = 0x4000 + 38;

        assert_eq!(
            text_color_setter(&text_color, |slot| {
                (slot == set_slot + 0x200).then_some(0xa000)
            }),
            Some(0xa000)
        );

        let set_hsla = decode(
            &bytes(concat!(
                "534883ec104889f3",
                "ff1500010000",
                "c7808800000001000000",
                "0f10030f11808c000000",
                "4883c4105bc3",
            )),
            0x5000,
        );

        assert!(set_hsla_matches(&set_hsla));

        let typography = decode(
            &bytes(concat!(
                "41565350",
                "89f34989fe48893c24",
                "ff1500010000",
                "0fb6d04c89f789de",
                "4883c4085b415e",
                "ff2500020000",
            )),
            0x6000,
        );
        let tail_slot = 0x6000 + 40;

        assert_eq!(
            typography_tail(&typography, |slot| {
                (slot == tail_slot + 0x200).then_some(0xb000)
            }),
            Some(0xb000)
        );

        let before_color = decode(
            &bytes(concat!("488b8c24a0020000", "8bb1380d0000", "4889c7",)),
            0x7000,
        );

        assert_eq!(
            header_colour_load(&before_color),
            Some((0x7000, 0x2a0, 0xd38))
        );
    }
}
