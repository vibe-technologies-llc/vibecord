use std::{
    collections::HashSet,
    sync::atomic::{AtomicUsize, Ordering},
    time::Duration,
};

use iced_x86::{Instruction, Mnemonic, OpKind, Register};
use vibecord_control::{Request, Response, known::message_logger};

use super::{
    asm::{
        decode_up_to, general_register, is_slot_call, only, only_after_dedup, slot_call_target,
        writes_its_first_operand,
    },
    control_feed::{Feed, Pace, settle_owed_redraw},
    ffi::{Original, frame_entry},
    theme_colours::ThemeNames,
};
use crate::{
    hook::{HookError, InlineHook},
    hooks::kits::{KitId, Kits},
    image::{Located, MainImage},
    parts::Part,
    registry::{Found, Hook, Need},
};

const ROW_ID_TEMPLATE: &[u8] = b"\x09chat-row-\xc0";
const EDITED_EVENT: &[u8] = b"MESSAGE_EDITED";
const TINTED_TOKENS: [&[u8]; 4] = [
    b"channels-default",
    b"text-default",
    b"text-muted",
    b"text-subtle",
];
const DANGER_TEXT_TOKEN: &[u8] = b"text-feedback-critical";
const COLOUR_SIZE: usize = size_of::<u32>();
const THEME_SLACK: usize = 0x40;
const TEMPLATE_REACH: usize = 0x40;
const ENTRY_REACH: usize = 16;
const COPY_REACH: usize = 3;
const PACE: Pace = Pace {
    fresh_for: Duration::from_millis(100),
    retry_after: Duration::from_secs(1),
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Colours {
    pub tinted: [usize; TINTED_TOKENS.len()],
    pub danger: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Kit {
    site: usize,
    build: usize,
    id_at: usize,
    theme_bytes: usize,
    colours: Colours,
}

type BuildContent =
    unsafe extern "C-unwind" fn(usize, *const u8, usize, usize, usize, *const u8) -> usize;

static KIT_ID_AT: AtomicUsize = AtomicUsize::new(0);
static KIT_THEME_BYTES: AtomicUsize = AtomicUsize::new(0);
static KIT_TINTED: [AtomicUsize; TINTED_TOKENS.len()] =
    [const { AtomicUsize::new(0) }; TINTED_TOKENS.len()];
static KIT_DANGER: AtomicUsize = AtomicUsize::new(0);
static BUILD_ORIGINAL: Original<BuildContent> = Original::new();
static DELETED: Feed<HashSet<u64>> = Feed::new("deleted messages", PACE, question, answered);

fn question() -> Request {
    Request::Query {
        plugin: message_logger::ID.to_owned(),
        question: message_logger::DELETED.to_owned(),
    }
}

fn answered(response: Response) -> Option<HashSet<u64>> {
    let Response::Answer { answer } = response else {
        return None;
    };

    if answer.is_null() {
        return Some(HashSet::new());
    }

    answer
        .get("messages")?
        .as_array()?
        .iter()
        .map(serde_json::Value::as_u64)
        .collect()
}

pub fn theme_colours(names: &ThemeNames, theme_bytes: usize) -> Option<Colours> {
    let field = |token: &[u8]| {
        let field = names.field_of(token)?;

        (field.is_multiple_of(COLOUR_SIZE) && field + COLOUR_SIZE <= theme_bytes).then_some(field)
    };

    let mut tinted = [0; TINTED_TOKENS.len()];

    for (kept, token) in tinted.iter_mut().zip(TINTED_TOKENS) {
        *kept = field(token)?;
    }

    Some(Colours {
        tinted,
        danger: field(DANGER_TEXT_TOKEN)?,
    })
}

fn immediate_into(instruction: &Instruction, register: Register) -> Option<usize> {
    let takes = matches!(instruction.mnemonic(), Mnemonic::Mov | Mnemonic::Add)
        && instruction.op0_kind() == OpKind::Register
        && general_register(instruction.op0_register()).map(|(full, _)| full)
            == general_register(register).map(|(full, _)| full)
        && matches!(
            instruction.op1_kind(),
            OpKind::Immediate32 | OpKind::Immediate32to64 | OpKind::Immediate8to64
        );

    takes.then(|| instruction.immediate(1) as usize)
}

fn same_register(one: Register, other: Register) -> bool {
    general_register(one).map(|(full, _)| full) == general_register(other).map(|(full, _)| full)
}

fn writes(instruction: &Instruction, register: Register) -> bool {
    instruction.op0_kind() == OpKind::Register
        && writes_its_first_operand(instruction)
        && same_register(instruction.op0_register(), register)
}

fn moves(instruction: &Instruction, into: Register, from: Register) -> bool {
    instruction.mnemonic() == Mnemonic::Mov
        && instruction.op0_kind() == OpKind::Register
        && instruction.op1_kind() == OpKind::Register
        && instruction.op0_register() == into
        && instruction.op1_register() == from
}

fn keeper_of_the_theme(code: &[Instruction]) -> Option<(usize, Register)> {
    code.iter()
        .take(ENTRY_REACH)
        .take_while(|instruction| !writes(instruction, Register::RSI))
        .enumerate()
        .find(|(_, instruction)| {
            instruction.mnemonic() == Mnemonic::Mov
                && instruction.op0_kind() == OpKind::Register
                && instruction.op1_kind() == OpKind::Register
                && instruction.op1_register() == Register::RSI
        })
        .map(|(at, instruction)| (at, instruction.op0_register()))
}

pub fn copied_theme_bytes(code: &[Instruction], theme_fields: usize) -> Option<usize> {
    let fits = theme_fields..theme_fields + THEME_SLACK;
    let (kept_at, keeper) = keeper_of_the_theme(code)?;

    code.iter()
        .enumerate()
        .skip(kept_at + 1)
        .take_while(|(_, instruction)| !writes(instruction, keeper))
        .find_map(|(at, instruction)| {
            let bytes = immediate_into(instruction, Register::EDX)?;
            let after = code.get(at + 1..)?.iter().take(COPY_REACH);

            let copies = fits.contains(&bytes)
                && after.clone().any(|next| moves(next, Register::RSI, keeper))
                && after.clone().any(|next| next.mnemonic() == Mnemonic::Call);

            copies.then_some(bytes)
        })
}

fn stack_offset(instruction: &Instruction) -> Option<usize> {
    let on_the_stack =
        instruction.memory_base() == Register::RSP && instruction.memory_index() == Register::None;

    on_the_stack.then(|| instruction.memory_displacement64() as usize)
}

pub fn formatted_slot(code: &[Instruction]) -> Option<usize> {
    let mut loaded: Vec<(Register, usize)> = Vec::new();
    let mut kept = None;

    for instruction in code {
        let register = instruction.op0_register();

        if instruction.mnemonic() == Mnemonic::Mov
            && instruction.op0_kind() == OpKind::Memory
            && instruction.op1_kind() == OpKind::Register
        {
            kept = loaded
                .iter()
                .find(|(value, _)| *value == instruction.op1_register())
                .map(|(_, slot)| *slot)
                .or(kept);
        }

        if instruction.op0_kind() == OpKind::Register && writes_its_first_operand(instruction) {
            loaded.retain(|(value, _)| !same_register(*value, register));
        }

        if instruction.mnemonic() == Mnemonic::Mov
            && instruction.op0_kind() == OpKind::Register
            && instruction.op1_kind() == OpKind::Memory
            && let Some(slot) = stack_offset(instruction)
        {
            loaded.push((register, slot));
        }
    }

    kept
}

pub fn overwritten(code: &[Instruction], slot: usize) -> bool {
    code.iter().any(|instruction| {
        instruction.op0_kind() == OpKind::Memory
            && writes_its_first_operand(instruction)
            && stack_offset(instruction) == Some(slot)
    })
}

fn id_slot(image: &MainImage, row: &[Instruction], sites: &[usize], call: usize) -> Option<usize> {
    let before_the_call = sites.iter().copied().filter(|&site| site < call);
    let first = before_the_call.clone().min()?;

    let slots: Vec<usize> = before_the_call
        .map(|site| formatted_slot(&decode_up_to(image, site, TEMPLATE_REACH)?))
        .collect::<Option<_>>()?;
    let slot = only_after_dedup(slots)?;

    let from = row.partition_point(|instruction| (instruction.ip() as usize) < first);
    let to = row.partition_point(|instruction| (instruction.ip() as usize) < call);

    (!overwritten(row.get(from..to)?, slot)).then_some(slot)
}

fn content_builder(
    image: &MainImage,
    row: &[Instruction],
    theme_fields: usize,
) -> Option<(usize, usize, usize)> {
    let events = image.find_data(EDITED_EVENT);
    let announcers: Vec<usize> = image
        .functions_holding(&image.lea_references(&events))
        .into_iter()
        .map(|function| function.start)
        .collect();

    let found = row.iter().filter_map(|call| {
        if !is_slot_call(call) {
            return None;
        }

        let build = slot_call_target(image, call)?;

        if !announcers.contains(&build) {
            return None;
        }

        let bytes = copied_theme_bytes(&image.function_code(build)?, theme_fields)?;

        Some((call.ip() as usize, build, bytes))
    });

    only(found)
}

pub fn resolve(image: &MainImage, names: Option<&ThemeNames>) -> Option<Kit> {
    let names = names.part("theme names")?;
    let templates = image.find_data(ROW_ID_TEMPLATE);
    let sites = image.lea_references(&templates);
    let function = only(image.functions_holding(&sites)).part("the chat row")?;
    let row = image
        .function_code(function.start)
        .part("the chat row's code")?;

    let theme_fields = names.names.len() * COLOUR_SIZE;
    let (site, build, theme_bytes) =
        content_builder(image, &row, theme_fields).part("the message content builder")?;
    let id_at = id_slot(image, &row, &sites, site).part("the message id")?;
    let colours = theme_colours(names, theme_bytes).part("the text colours")?;

    Some(Kit {
        site,
        build,
        id_at,
        theme_bytes,
        colours,
    })
}

pub fn publish(kit: Kit) {
    KIT_ID_AT.store(kit.id_at, Ordering::Release);
    KIT_THEME_BYTES.store(kit.theme_bytes, Ordering::Release);
    KIT_DANGER.store(kit.colours.danger, Ordering::Release);

    for (kept, at) in KIT_TINTED.iter().zip(kit.colours.tinted) {
        kept.store(at, Ordering::Release);
    }
}

pub fn tint(theme: &mut [u32], colours: Colours) {
    let Some(&danger) = theme.get(colours.danger / COLOUR_SIZE) else {
        return;
    };

    for at in colours.tinted {
        if let Some(colour) = theme.get_mut(at / COLOUR_SIZE) {
            *colour = danger;
        }
    }
}

fn published_colours() -> Colours {
    Colours {
        tinted: KIT_TINTED.each_ref().map(|at| at.load(Ordering::Acquire)),
        danger: KIT_DANGER.load(Ordering::Acquire),
    }
}

fn is_deleted(message: u64) -> bool {
    settle_owed_redraw();

    DELETED
        .latest()
        .is_some_and(|deleted| deleted.contains(&message))
}

unsafe fn tinted_copy(theme: *const u8, bytes: usize) -> Vec<u32> {
    let mut copy = vec![0_u32; bytes / COLOUR_SIZE];

    unsafe {
        theme.copy_to_nonoverlapping(copy.as_mut_ptr().cast::<u8>(), copy.len() * COLOUR_SIZE);
    }

    tint(&mut copy, published_colours());

    copy
}

frame_entry!(build_entry, [], r9, build_content);

unsafe extern "C-unwind" fn build_content(
    built: usize,
    theme: *const u8,
    third: usize,
    fourth: usize,
    fifth: usize,
    frame: *const u8,
) -> usize {
    let id = unsafe {
        frame
            .add(KIT_ID_AT.load(Ordering::Acquire))
            .cast::<u64>()
            .read_unaligned()
    };
    let bytes = KIT_THEME_BYTES.load(Ordering::Acquire);

    let tinted = (!theme.is_null() && is_deleted(id)).then(|| unsafe { tinted_copy(theme, bytes) });
    let theme = tinted
        .as_ref()
        .map_or(theme, |copy| copy.as_ptr().cast::<u8>());

    unsafe { BUILD_ORIGINAL.get()(built, theme, third, fourth, fifth, frame) }
}

pub struct DeletedTint;

impl Hook for DeletedTint {
    fn id(&self) -> &'static str {
        "deleted-message-tint"
    }

    fn summary(&self) -> &'static str {
        "draws the messages Message Logger kept after their deletion in the danger text colour"
    }

    fn requires(&self) -> &'static [Need] {
        &[Need::Kit(KitId::DeletedTint)]
    }

    fn locate(&self, _image: &MainImage, kits: &Kits, _found: &mut Found) -> Located {
        kits.deleted_tint
            .map_or(Located::NotFound, |kit| Located::At(kit.site))
    }

    unsafe fn install(
        &self,
        target: *mut u8,
        kits: &Kits,
        _found: &Found,
    ) -> Result<InlineHook, HookError> {
        let Some(kit) = kits.deleted_tint else {
            return Err(HookError::Unresolved { ip: target as u64 });
        };

        BUILD_ORIGINAL.set(kit.build);
        DELETED.refresh();

        unsafe { InlineHook::redirect_call(target, build_entry as *const u8) }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::hooks::asm::decode;

    const BUILDER_COPY: [u8; 33] = [
        0x49, 0x89, 0xf4, 0x49, 0x89, 0xfe, 0x49, 0x8d, 0xbe, 0x68, 0x02, 0x00, 0x00, 0xba, 0xc4,
        0x0b, 0x00, 0x00, 0x4c, 0x89, 0xe6, 0x41, 0xff, 0xd5, 0x4d, 0x89, 0xc4, 0x90, 0x90, 0x90,
        0x90, 0x90, 0xc3,
    ];

    const ROW_ID_ARGUMENT: [u8; 29] = [
        0x48, 0x8d, 0x84, 0x24, 0x30, 0x04, 0x00, 0x00, 0x48, 0x8b, 0x4c, 0x24, 0x20, 0x48, 0x89,
        0x08, 0x48, 0x8d, 0x94, 0x24, 0xa0, 0x1b, 0x00, 0x00, 0x48, 0x89, 0x02, 0x90, 0x90,
    ];

    fn names() -> ThemeNames {
        ThemeNames {
            names: vec![
                b"channels-default",
                b"text-default",
                b"text-muted",
                b"text-subtle",
                b"text-feedback-critical",
            ],
            origin: 0,
        }
    }

    #[test]
    fn a_builder_names_how_much_theme_it_copies() {
        let code = decode(&BUILDER_COPY, 0x1000);

        assert_eq!(copied_theme_bytes(&code, 0xbc0), Some(0xbc4));
        assert_eq!(copied_theme_bytes(&code, 0xc40), None);
        assert_eq!(copied_theme_bytes(&code, 0x800), None);
    }

    #[test]
    fn the_id_is_the_stack_value_the_row_name_formats() {
        let code = decode(&ROW_ID_ARGUMENT, 0x1000);

        assert_eq!(formatted_slot(&code), Some(0x20));
        assert!(!overwritten(&code, 0x20));
        assert!(overwritten(
            &decode(&[0x48, 0x89, 0x44, 0x24, 0x20], 0x1000),
            0x20
        ));
    }

    #[test]
    fn the_colours_must_lie_inside_the_theme() {
        let colours = theme_colours(&names(), 20).unwrap();

        assert_eq!(colours.tinted, [0, 4, 8, 12]);
        assert_eq!(colours.danger, 16);
        assert_eq!(theme_colours(&names(), 16), None);
    }

    #[test]
    fn a_tint_paints_the_text_colours_and_no_other() {
        let mut theme = [1_u32, 2, 3, 4, 0xaa, 6];

        tint(&mut theme, theme_colours(&names(), 24).unwrap());

        assert_eq!(theme, [0xaa, 0xaa, 0xaa, 0xaa, 0xaa, 6]);
    }

    #[test]
    fn an_answer_lists_the_deleted_ids_and_an_off_plugin_none() {
        let answer = |value| answered(Response::Answer { answer: value });

        assert_eq!(
            answer(json!({ "messages": [5, 6] })),
            Some(HashSet::from([5, 6]))
        );
        assert_eq!(answer(serde_json::Value::Null), Some(HashSet::new()));
        assert_eq!(answer(json!({ "messages": ["5"] })), None);
    }
}
