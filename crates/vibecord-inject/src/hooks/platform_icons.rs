use std::{
    panic::{AssertUnwindSafe, catch_unwind},
    sync::OnceLock,
};

use iced_x86::{Instruction, Mnemonic, OpKind, Register};

use super::{
    asm::decode,
    frames,
    platforms::{
        PLATFORM_COUNT, Place, STATUS_COUNT, drawn_in_chat, owner_of, platforms_of,
        refresh_in_background, remember_colours, shows, status_colour, statuses,
        watch_chat_in_background,
    },
    settings_icon::{icon_index, icon_names},
    silent_typing_button::button_kit,
    text_field::slot_call,
    theme_colours,
};
use crate::{
    hook::{HookError, InlineHook},
    image::{Located, MainImage},
    parts::{self, Part},
    registry::Hook,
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
const MESSAGE_SITES: usize = 4;
const ITEMS_READ: usize = 4;
const CONTAINER_ARGUMENTS: usize = 4;
const ITEM_WORDS_STORED: [usize; 3] = [0, 1, 2];
const ARGUMENT_REGISTERS: [Register; CONTAINER_ARGUMENTS] =
    [Register::RDI, Register::RSI, Register::RDX, Register::RCX];
const GPRS: usize = 16;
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
pub struct MessageSite {
    pub call: usize,
    pub container: usize,
    pub item_wrap: usize,
    pub message_slot: usize,
    pub items_arg: usize,
}

#[derive(Clone, Copy, Debug)]
struct Kit {
    icons: [Option<u16>; PLATFORM_COUNT],
    colours: [Option<usize>; STATUS_COUNT],
    sites: [Option<Site>; SITES],
    messages: [Option<MessageSite>; MESSAGE_SITES],
    row: Option<[usize; ROW_SETTERS]>,
}

#[repr(C, align(16))]
struct Spec([u8; SPEC_BYTES]);

type BuilderFn = extern "C-unwind" fn(u64, *const u8) -> u64;
type NewFn = extern "C-unwind" fn() -> u64;
type NodeFn = extern "C-unwind" fn(u64) -> u64;
type SetFn = extern "C-unwind" fn(u64, u64) -> u64;
type ScaleFn = extern "C-unwind" fn(usize) -> f32;
type IconFn = extern "C-unwind" fn(u64, *const u8) -> u64;
type AppendFn = extern "C-unwind" fn(u64, u64) -> u64;
type SpacingFn = extern "C-unwind" fn(u64) -> f32;
type GapFn = extern "C-unwind" fn(u64, f32) -> u64;
type ContainerFn = extern "C-unwind" fn(u64, u64, u64, u64) -> u64;

static KIT: OnceLock<Option<Kit>> = OnceLock::new();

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

pub fn until_return(instructions: Vec<Instruction>) -> Vec<Instruction> {
    let end = instructions
        .iter()
        .position(|instruction| instruction.mnemonic() == Mnemonic::Ret)
        .map_or(instructions.len(), |at| at + 1);

    instructions.into_iter().take(end).collect()
}

pub fn read_usize(image: &MainImage, address: usize) -> Option<usize> {
    let bytes = image.readable(address, WORD)?;

    Some(usize::from_le_bytes(bytes.try_into().ok()?))
}

pub fn function<T: Copy>(address: usize) -> T {
    unsafe { std::mem::transmute_copy::<usize, T>(&address) }
}

pub fn is_stack_read(instruction: &Instruction) -> bool {
    instruction.mnemonic() == Mnemonic::Mov
        && instruction.op0_kind() == OpKind::Register
        && instruction.op0_register().is_gpr64()
        && instruction.op1_kind() == OpKind::Memory
        && instruction.memory_base() == Register::RSP
        && instruction.memory_index() == Register::None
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
        .map(|slot| read_usize(image, *slot).filter(|target| image.is_code(*target)))
        .collect();
    let [new, style, set, icon, append] = targets?[..] else {
        return None;
    };
    let scale = if calls.scale_in_slot {
        read_usize(image, calls.scale).filter(|target| image.is_code(*target))?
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
        let builder = read_usize(image, slot).filter(|builder| image.is_code(*builder))?;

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
                .filter_map(|slot| read_usize(image, slot))
                .collect();
            let made = targets.iter().rposition(|target| *target == crown.new)?;
            let made_at = before_call.iter().rposition(|instruction| {
                slot_call(instruction).and_then(|slot| read_usize(image, slot)) == Some(crown.new)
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
                gap: line_gap(&before_call[made_at..], |slot| read_usize(image, slot)),
            })
        })
        .collect();

    sites.sort_unstable_by_key(|site| site.call);
    sites.dedup_by_key(|site| site.call);

    let calls: Vec<usize> = sites.iter().map(|site| site.call).collect();

    report_unread(image, &anchors, &calls, "the member row");

    sites
}

pub fn synced_before(image: &MainImage, site: usize, reach: usize) -> Option<Vec<Instruction>> {
    let (from, code) = image.code_before(site, reach)?;

    (0..SYNC_TRIES).find_map(|skip| {
        let instructions = decode(code.get(skip..)?, from + skip);

        (instructions.last()?.next_ip() as usize == site).then_some(instructions)
    })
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

pub fn gpr(register: Register) -> Option<usize> {
    let from = |first: Register| (register as usize).checked_sub(first as usize);

    let index = if register.is_gpr64() {
        from(Register::RAX)?
    } else if register.is_gpr32() {
        from(Register::EAX)?
    } else if register.is_gpr16() {
        from(Register::AX)?
    } else if register.is_gpr8() {
        match from(Register::AL)? {
            low @ 0..4 => low,
            high => high - 4,
        }
    } else {
        return None;
    };

    (index < GPRS).then_some(index)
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

pub fn slot_kept(instructions: &[Instruction], slot: usize) -> bool {
    let mut depth: i64 = 0;

    for instruction in instructions {
        let on_rsp = instruction.op0_kind() == OpKind::Register
            && instruction.op0_register() == Register::RSP;

        if instruction.mnemonic() == Mnemonic::Ret
            || instruction.mnemonic() != Mnemonic::Push
                && stores_at(instruction, Register::RSP, slot as i64 + depth)
        {
            return false;
        }

        match instruction.mnemonic() {
            Mnemonic::Push => depth += WORD as i64,
            Mnemonic::Pop => depth -= WORD as i64,

            Mnemonic::Add | Mnemonic::Sub if on_rsp => {
                if !matches!(
                    instruction.op1_kind(),
                    OpKind::Immediate8to64 | OpKind::Immediate32to64
                ) {
                    return false;
                }

                let moved = instruction.immediate(1) as i64;

                depth += if instruction.mnemonic() == Mnemonic::Sub {
                    moved
                } else {
                    -moved
                };
            }

            _ if on_rsp => return false,
            _ => {}
        }
    }

    depth == 0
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
        .and_then(|slot| read_usize(image, slot))
}

fn message_sites(image: &MainImage, new: usize) -> Vec<MessageSite> {
    let probes = image.lea_references(
        &image
            .find_data(NAME_PROBE)
            .into_iter()
            .flat_map(|text| [text, text - 1])
            .collect::<Vec<_>>(),
    );
    let inline_styles = image.lea_references(&image.find_data(INLINE_ANCHOR));

    let slot_target = |slot| read_usize(image, slot);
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
        first_slot_target(image, item_wrap).and_then(|wrapper| first_slot_target(image, wrapper))
            == Some(new)
    };

    let site_at = |lea: usize| {
        let before = synced_before(image, lea, HEADER_REACH)?;
        let name_call = before.iter().find(|instruction| {
            slot_call(instruction)
                .and_then(slot_target)
                .is_some_and(is_name_builder)
        })?;
        let (spill, message_slot) =
            rdi_spill(&synced_before(image, name_call.ip() as usize, SPILL_REACH)?)?;

        let after = until_return(decode(image.code(lea, CONTAINER_REACH)?, lea));
        let slot_calls: Vec<&Instruction> = after
            .iter()
            .filter(|instruction| slot_call(instruction).is_some())
            .collect();
        let at = slot_calls.iter().rposition(|instruction| {
            slot_call(instruction)
                .and_then(slot_target)
                .is_some_and(is_container)
        })?;

        let call = slot_calls[at].ip() as usize;
        let container = slot_call(slot_calls[at]).and_then(slot_target)?;
        let item_wrap = slot_call(slot_calls.get(at.checked_sub(1)?)?)
            .and_then(slot_target)
            .filter(|item_wrap| is_item_wrap(*item_wrap))?;

        let kept = decode(image.code(spill, call - spill)?, spill);
        let items_arg = items_argument(&kept)?;

        (kept.last()?.next_ip() as usize == call && slot_kept(&kept[1..], message_slot)).then_some(
            MessageSite {
                call,
                container,
                item_wrap,
                message_slot,
                items_arg,
            },
        )
    };

    let times = image.lea_references(&image.find_data(MESSAGE_TIME));

    let mut sites: Vec<MessageSite> = times.iter().copied().filter_map(site_at).collect();

    sites.sort_unstable_by_key(|site| site.call);
    sites.dedup_by_key(|site| site.call);

    let calls: Vec<usize> = sites.iter().map(|site| site.call).collect();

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

fn resolve(image: &MainImage) -> Option<Kit> {
    let names = icon_names(image).part("names")?;
    let crown = icon_index(names, CROWN_ICON).part("crown")?;

    let sites = filled(row_sites(image, crown)).part("sites")?;
    let messages = sites[0].map_or([None; MESSAGE_SITES], |site| {
        filled(message_sites(image, site.crown.new)).unwrap_or_default()
    });

    let row = button_kit().zip(sites[0]).and_then(|(button, site)| {
        row_setters(image, &site, [button.centring[0], button.centring[1]])
    });

    Some(Kit {
        row,
        icons: PLATFORM_ICONS.map(|name| icon_index(names, name)),
        colours: STATUS_TOKENS.map(|token| theme_colours::field_offset(image, token)),
        sites,
        messages,
    })
}

fn resolved(image: &MainImage) -> Option<Kit> {
    *KIT.get_or_init(|| resolve(image))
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

pub fn ui_scale(image: &MainImage) -> Option<UiScale> {
    resolved(image)?
        .sites
        .iter()
        .flatten()
        .next()
        .map(|site| site.crown.ui_scale())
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

    let user = unsafe { frame.add(site.id_slot).cast::<u64>().read_unaligned() };

    if !shows(Place::MemberList) {
        return node;
    }

    match platforms_of(user) {
        0 => node,
        platforms => append_icons(kit, site, node, platforms),
    }
}

fn icon_item(kit: &Kit, site: &MessageSite, first: u64, frame: *const u8) -> Option<u64> {
    let member = kit.sites[0]?;

    if !shows(Place::Messages) {
        return None;
    }

    let message = unsafe { frame.add(site.message_slot).cast::<u64>().read_unaligned() };
    let platforms = owner_of(message).map_or(0, platforms_of);

    drawn_in_chat(message, platforms);

    if platforms == 0 {
        return None;
    }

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
    let icons = append(icons, new());

    let item = function::<NodeFn>(site.item_wrap)(icons);
    let item = kit
        .row
        .map_or(item, |[_, centre]| function::<NodeFn>(centre)(item));

    Some(match first {
        0 => item,
        tag => append(item, tag),
    })
}

#[unsafe(naked)]
extern "C" fn crown_entry() {
    std::arch::naked_asm!(
        "mov rdx, [rsp]",
        "lea rcx, [rsp + 8]",
        "jmp {detour}",
        detour = sym crown_detour,
    )
}

extern "C-unwind" fn crown_detour(
    node: u64,
    crown: *const u8,
    returned_to: usize,
    frame: *const u8,
) -> u64 {
    let Some(Some(kit)) = KIT.get() else {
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

#[unsafe(naked)]
extern "C" fn container_entry() {
    std::arch::naked_asm!(
        "mov r8, [rsp]",
        "lea r9, [rsp + 8]",
        "jmp {detour}",
        detour = sym container_detour,
    )
}

extern "C-unwind" fn container_detour(
    first: u64,
    second: u64,
    third: u64,
    fourth: u64,
    returned_to: usize,
    frame: *const u8,
) -> u64 {
    let mut arguments = [first, second, third, fourth];

    let Some(Some(kit)) = KIT.get() else {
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
    let container = function::<ContainerFn>(site.container);

    let items = arguments[site.items_arg] as *const u64;
    let mut replaced = [0_u64; ITEMS_READ];

    unsafe { std::ptr::copy_nonoverlapping(items, replaced.as_mut_ptr(), ITEMS_READ) };

    if let Ok(Some(first)) = catch_unwind(AssertUnwindSafe(|| {
        icon_item(kit, site, replaced[0], frame)
    })) {
        replaced[0] = first;
        arguments[site.items_arg] = replaced.as_ptr() as u64;
    }

    let [first, second, third, fourth] = arguments;

    container(first, second, third, fourth)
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

    fn locate(&self, image: &MainImage) -> Located {
        resolved(image)
            .and_then(|kit| kit.sites[INDEX])
            .map_or(missing_place(INDEX), |site| Located::At(site.call))
    }

    unsafe fn install(&self, target: *mut u8) -> Result<InlineHook, HookError> {
        if !matches!(KIT.get(), Some(Some(kit)) if kit.sites[INDEX].is_some()) {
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
            "draws the author's platforms as icons after their name on messages (Platform \
             Indicators)"
        } else {
            "the same for another of the message header's builders (Platform Indicators)"
        }
    }

    fn locate(&self, image: &MainImage) -> Located {
        let _ = frames::resolve(image);

        resolved(image)
            .and_then(|kit| kit.messages[INDEX])
            .map_or(missing_place(INDEX), |site| Located::At(site.call))
    }

    unsafe fn install(&self, target: *mut u8) -> Result<InlineHook, HookError> {
        if !matches!(KIT.get(), Some(Some(kit)) if kit.messages[INDEX].is_some()) {
            return Err(HookError::Unresolved { ip: target as u64 });
        }

        let installed = unsafe { InlineHook::redirect_call(target, container_entry as *const u8) }?;

        watch_chat_in_background();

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
}
