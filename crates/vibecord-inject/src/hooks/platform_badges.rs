use std::{
    ffi::c_void,
    panic::{AssertUnwindSafe, catch_unwind},
    sync::OnceLock,
};

use iced_x86::{Instruction, Mnemonic, OpKind, Register};

use super::{
    asm::{
        KEPT_REGISTERS, behind_thunk, decode, decode_up_to, direct_call_target, first_call_of, gpr,
        is_stack_read, read_word, slot_call, until_return,
    },
    ffi::{Original, Scratch, frame_entry, function},
    kits::{KitId, Kits},
    platform_icons::{
        self, PLATFORM_ICONS, UiScale, append_platform_row, crown_call, remember_theme_colours,
        stored_by,
    },
    platforms::{
        PLATFORM_COUNT, Place, platforms_of, refresh_in_background, shows, status_colour, statuses,
    },
    settings_icon::{icon_index, icon_names},
    settings_view::ViewKit,
    widgets::ButtonKit,
};
use crate::{
    hook::{HookError, InlineHook},
    image::{Located, MainImage},
    parts::{self, Part},
    registry::{Found, Hook, Need},
    scan::Pattern,
};

const DM_ANCHOR: Anchor = Anchor {
    text: b"dm-name-box",
    avatar_before: 0x4000,
    parent: Parent::Div,
    place: Place::DmList,
};
const FRIEND_ANCHOR: Anchor = Anchor {
    text: b"friend-row-name",
    avatar_before: 0xa000,
    parent: Parent::Other,
    place: Place::FriendsPage,
};
const ANCHORS: [Anchor; CHILD_SITES] = [DM_ANCHOR, FRIEND_ANCHOR];
const CHILD_SITES: usize = 2;
const FRIEND_OPEN_DM_KEY: &[u8] = b"FRIENDS_ROW_ACCESSIBILITY_LABEL_OPEN_DM";
const FRIEND_ID_TEMPLATE: &[u8] = b"\x07friend-\xc0\x00";
const NAME_LINE_TEMPLATE: &[u8] = b"\xc0\x0a-name-line\x00";
const USERNAME_TEMPLATE: &[u8] = b"\xc0\x09-username\x00";
const PROFILE_OPEN_NAME: &[u8] = b"profile-open-name";
const CARD_NAME_ID: &[u8] = b"active-now-name";
const CARD_NAME_REACH: usize = 0x100;
const CONSTRUCTOR_DECODE: usize = 0x80;
const ANCHOR_REACH: usize = 0x1000;
const AVATAR_BUILDER_DECODE: usize = 0x100;
const AVATAR_STACK_BYTES: u64 = 0x30;
const AVATAR_STACK_ARGS: usize = 6;
const FRIEND_LINE_REACH: usize = 0x200;
const USERNAME_BUILDER_DECODE: usize = 0x300;
const FORMATTER_DECODE: usize = 0x100;
const FORMAT_LOAD_WITHIN: usize = 12;
const ARGUMENT_SETUP: usize = 16;
const UNCHECKED_SLOT: usize = usize::MAX >> 1;
const WORD: usize = size_of::<usize>();
const CENTRE_SETTER: &str = "41 56 53 50 48 89 f3 49 89 fe 48 89 f7 ff 15 ? ? ? ?";
const CENTRE_SETTER_AT: usize = 1;
const CALLEE_DECODE: usize = 0x60;
const PROFILE_KEY_DECODE: usize = 0x100;
const CALL_BEFORE_REACH: usize = 0x20;
const SYNC_TRIES: usize = 16;
const ID_KEY_AT: usize = 8;
const ICON_PIXELS: f32 = 16.0;
const UNSCALED: f32 = 1.0;
const ICON_GAP_REMS: f32 = 0.25;
const ALL_ARGUMENT_REGISTERS: [Register; 6] = [
    Register::RDI,
    Register::RSI,
    Register::RDX,
    Register::RCX,
    Register::R8,
    Register::R9,
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Parent {
    Div,
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Anchor {
    text: &'static [u8],
    avatar_before: usize,
    parent: Parent,
    place: Place,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChildSite {
    pub call: usize,
    pub original: usize,
    pub key_slot: usize,
    pub avatar_slot: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FriendNodeSite {
    pub call: usize,
    pub builder: usize,
    pub friend_at: usize,
    pub user_at: usize,
    pub theme_at: Option<usize>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FriendSite {
    Child(ChildSite),
    Node(FriendNodeSite),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProfileSite {
    pub builder: usize,
    pub id_at: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CardNameSite {
    pub call: usize,
    pub original: usize,
    pub key_at: usize,
}

#[derive(Clone, Copy, Debug)]
pub struct Places {
    dm: Option<ChildSite>,
    friends: Option<FriendSite>,
    profile: Option<ProfileSite>,
    card_name: Option<CardNameSite>,
}

#[derive(Clone, Copy, Debug)]
pub struct Kit {
    view: ViewKit,
    button: ButtonKit,
    svg_into_any: usize,
    scale: Option<UiScale>,
    pub centre: Option<usize>,
    icons: [Option<u16>; PLATFORM_COUNT],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct IconPath {
    ptr: *const u8,
    len: usize,
}

type MakeFn = extern "C-unwind" fn(*mut u8, *const c_void) -> *mut u8;
type RestyleFn = extern "C-unwind" fn(*mut u8, *mut u8) -> *mut u8;
type ChildFn = extern "C-unwind" fn(*mut u8, *mut u8, *mut u8) -> *mut u8;
type NodeBuilderFn = extern "C-unwind" fn(u64, *const u8) -> u64;
type IconPathFn = extern "C-unwind" fn(u32) -> IconPath;
type PathFn = extern "C-unwind" fn(*mut u8, *mut u8, *const u8, usize) -> *mut u8;
type SizeFn = extern "C-unwind" fn(*mut u8, *mut u8, f32) -> *mut u8;
type ColourFn = extern "C-unwind" fn(*mut u8, *mut u8, u32) -> *mut u8;
type ProfileFn = extern "C-unwind" fn(*mut u8, *mut u8, usize, usize, usize, usize) -> *mut u8;
type ElementFn = extern "C-unwind" fn(*mut u8, *mut u8, usize, usize) -> *mut u8;

static KIT: OnceLock<Kit> = OnceLock::new();
static PLACES: OnceLock<Places> = OnceLock::new();
static PROFILE_ORIGINAL: Original<ProfileFn> = Original::new();
static CARD_NAME_ORIGINAL: Original<ElementFn> = Original::new();
static FRIEND_NODE_ORIGINAL: Original<NodeBuilderFn> = Original::new();

fn first_slot_target(image: &MainImage, function: usize) -> Option<usize> {
    let code = image.code(function, CALLEE_DECODE)?;

    decode(code, function)
        .iter()
        .find_map(slot_call)
        .and_then(|slot| read_word(image, slot))
        .filter(|target| image.is_code(*target))
}

fn is_xor_edx(instruction: &Instruction) -> bool {
    instruction.mnemonic() == Mnemonic::Xor
        && instruction.op0_kind() == OpKind::Register
        && instruction.op0_register() == Register::EDX
        && instruction.op1_kind() == OpKind::Register
        && instruction.op1_register() == Register::EDX
}

fn rsp_rise(instruction: &Instruction) -> i64 {
    let adjusts_rsp = instruction.op_count() == 2
        && instruction.op0_kind() == OpKind::Register
        && instruction.op0_register() == Register::RSP
        && matches!(
            instruction.op1_kind(),
            OpKind::Immediate8to64 | OpKind::Immediate32to64
        );

    match instruction.mnemonic() {
        Mnemonic::Push => -(WORD as i64),
        Mnemonic::Pop => WORD as i64,
        Mnemonic::Add if adjusts_rsp => instruction.immediate(1) as i64,
        Mnemonic::Sub if adjusts_rsp => -(instruction.immediate(1) as i64),
        _ => 0,
    }
}

pub fn avatar_call(
    leading: &[Instruction],
    is_shared: impl Fn(usize) -> bool,
) -> Option<(usize, usize)> {
    let mut loads = leading.iter().enumerate().filter_map(|(at, instruction)| {
        let slot = slot_call(instruction).filter(|slot| is_shared(*slot))?;
        let setup = &leading[at.saturating_sub(ARGUMENT_SETUP)..at];

        let last_write_of = |register: Register| {
            setup
                .iter()
                .rposition(|instruction| writes(instruction, register))
        };

        if !setup
            .get(last_write_of(Register::RDX)?)
            .is_some_and(is_xor_edx)
        {
            return None;
        }

        let load = last_write_of(Register::RSI).filter(|&load| {
            is_stack_read(&setup[load]) && setup[load].op0_register() == Register::RSI
        })?;

        Some((slot, at.saturating_sub(ARGUMENT_SETUP) + load))
    });

    let (slot, load) = loads.next()?;

    if loads.next().is_some() {
        return None;
    }

    let rise: i64 = leading[load..].iter().map(rsp_rise).sum();
    let key = usize::try_from(leading[load].memory_displacement64() as i64 - rise).ok()?;

    Some((slot, key))
}

pub fn is_avatar_builder(body: &[Instruction]) -> bool {
    let Some(entry) = first_call_of(body) else {
        return false;
    };

    if !entry.keeps(&ALL_ARGUMENT_REGISTERS) {
        return false;
    }

    body[entry.at + 1..]
        .windows(2)
        .enumerate()
        .any(|(at, pair)| {
            let [call, cleanup] = pair else {
                return false;
            };
            let indirect_call = call.mnemonic() == Mnemonic::Call
                && call.op0_kind() == OpKind::Memory
                && !call.is_ip_rel_memory_operand();
            let pops_six = cleanup.mnemonic() == Mnemonic::Add
                && cleanup.op0_kind() == OpKind::Register
                && cleanup.op0_register() == Register::RSP
                && matches!(
                    cleanup.op1_kind(),
                    OpKind::Immediate8to64 | OpKind::Immediate32to64
                )
                && cleanup.immediate(1) == AVATAR_STACK_BYTES;

            if !indirect_call || !pops_six {
                return false;
            }

            let pushes = body[entry.at + 1..entry.at + 1 + at]
                .iter()
                .rev()
                .take_while(|instruction| {
                    matches!(instruction.mnemonic(), Mnemonic::Push | Mnemonic::Mov)
                })
                .filter(|instruction| instruction.mnemonic() == Mnemonic::Push)
                .count();

            pushes == AVATAR_STACK_ARGS
        })
}

fn child_site(
    image: &MainImage,
    anchor: &Anchor,
    view: &ViewKit,
    convert: usize,
) -> Option<ChildSite> {
    let target_of = |slot: usize| read_word(image, slot).filter(|target| image.is_code(*target));
    let is_child = |target: usize| match anchor.parent {
        Parent::Div => target == view.picks.child,

        Parent::Other => {
            target != view.picks.child && first_slot_target(image, target) == Some(convert)
        }
    };
    let is_avatar = |slot: usize| {
        target_of(slot)
            .and_then(|target| {
                image
                    .code(target, AVATAR_BUILDER_DECODE)
                    .map(|code| (target, code))
            })
            .is_some_and(|(target, code)| is_avatar_builder(&decode(code, target)))
    };

    let mut found = image
        .lea_references(&image.find_data(anchor.text))
        .into_iter()
        .filter_map(|lea| {
            let after = decode(image.code(lea, ANCHOR_REACH)?, lea);
            let after = after.get(1..)?;

            let call = crown_call(after, UNCHECKED_SLOT, |slot| {
                target_of(slot).is_some_and(is_child)
            })?;
            let at = after
                .iter()
                .position(|instruction| instruction.ip() as usize == call)?;
            let original = target_of(slot_call(&after[at])?)?;

            let mut leading = decode_up_to(image, lea, anchor.avatar_before)?;

            leading.extend_from_slice(&after[..at]);

            let (avatar_slot, key_slot) = avatar_call(&leading, is_avatar)?;

            let still = crown_call(after, key_slot, |slot| {
                target_of(slot).is_some_and(is_child)
            });

            if still != Some(call) {
                return None;
            }

            Some(ChildSite {
                call,
                original,
                key_slot,
                avatar_slot,
            })
        });

    let site = found.next()?;

    found.next().is_none().then_some(site)
}

pub fn spilled_argument_slot(
    body: &[Instruction],
    argument: Register,
    up_to: usize,
) -> Option<usize> {
    let mut holders = vec![argument];
    let mut spilled = None;

    for instruction in body.iter().take(up_to) {
        if let Some(slot) = spilled {
            let overwrites_slot = instruction.op_count() > 0
                && instruction.op0_kind() == OpKind::Memory
                && instruction.memory_base() == Register::RSP
                && instruction.memory_index() == Register::None
                && !matches!(instruction.mnemonic(), Mnemonic::Cmp | Mnemonic::Test)
                && instruction.memory_displacement64() as usize == slot;

            if overwrites_slot {
                return None;
            }

            continue;
        }

        let spills_holder = instruction.mnemonic() == Mnemonic::Mov
            && instruction.op0_kind() == OpKind::Memory
            && instruction.memory_base() == Register::RSP
            && instruction.memory_index() == Register::None
            && instruction.op1_kind() == OpKind::Register
            && instruction.op1_register().is_gpr64()
            && holders.contains(&instruction.op1_register());

        if spills_holder {
            spilled = Some(instruction.memory_displacement64() as usize);

            continue;
        }

        if instruction.mnemonic() == Mnemonic::Call {
            holders.retain(|register| KEPT_REGISTERS.contains(register));

            continue;
        }

        if let Some(source) = copied_into(instruction, instruction.op0_register())
            && holders.contains(&source)
        {
            let destination = instruction.op0_register();

            if !holders.contains(&destination) {
                holders.push(destination);
            }

            continue;
        }

        if instruction.op_count() > 0
            && instruction.op0_kind() == OpKind::Register
            && writes(instruction, instruction.op0_register())
            && let Some(written) = gpr(instruction.op0_register())
        {
            holders.retain(|register| gpr(*register) != Some(written));
        }
    }

    spilled
}

pub fn friend_user_offset(formatter: &[Instruction], templates: &[usize]) -> Option<usize> {
    let lea_at = formatter.iter().position(|instruction| {
        instruction.mnemonic() == Mnemonic::Lea
            && instruction.op0_register() == Register::RSI
            && instruction.is_ip_rel_memory_operand()
            && templates.contains(&(instruction.ip_rel_memory_address() as usize))
    })?;

    formatter[lea_at.saturating_sub(FORMAT_LOAD_WITHIN)..lea_at]
        .iter()
        .rev()
        .find_map(|instruction| {
            (instruction.mnemonic() == Mnemonic::Mov
                && instruction.op0_kind() == OpKind::Register
                && instruction.op0_register().is_gpr64()
                && instruction.op1_kind() == OpKind::Memory
                && instruction.memory_base() == Register::RSI
                && instruction.memory_index() == Register::None)
                .then(|| instruction.memory_displacement64() as usize)
        })
}

pub fn packed_argument_offset(setup: &[Instruction], source_slot: usize) -> Option<usize> {
    let args_set = setup.iter().rposition(|instruction| {
        instruction.mnemonic() == Mnemonic::Lea
            && instruction.op0_register() == Register::RSI
            && instruction.memory_base() == Register::RSP
            && instruction.memory_index() == Register::None
    })?;

    let mut holders: Vec<Register> = Vec::new();
    let mut stored = None;

    for (at, instruction) in setup.iter().enumerate() {
        if is_stack_read(instruction) && instruction.memory_displacement64() as usize == source_slot
        {
            let destination = instruction.op0_register();

            if !holders.contains(&destination) {
                holders.push(destination);
            }

            continue;
        }

        if at > args_set
            && instruction.mnemonic() == Mnemonic::Mov
            && instruction.op0_kind() == OpKind::Memory
            && instruction.memory_base() == Register::RSI
            && instruction.memory_index() == Register::None
            && instruction.op1_kind() == OpKind::Register
            && holders.contains(&instruction.op1_register())
        {
            stored = Some(instruction.memory_displacement64() as usize);

            continue;
        }

        if instruction.op_count() > 0
            && instruction.op0_kind() == OpKind::Register
            && writes(instruction, instruction.op0_register())
            && let Some(written) = gpr(instruction.op0_register())
        {
            holders.retain(|register| gpr(*register) != Some(written));
        }
    }

    stored
}

pub fn is_username_builder(
    body: &[Instruction],
    real_new: usize,
    target_of: impl Fn(usize) -> Option<usize>,
    behind: impl Fn(usize) -> usize,
    templates: &[usize],
) -> bool {
    let calls_new = body.iter().any(|instruction| {
        slot_call(instruction)
            .and_then(&target_of)
            .is_some_and(|target| behind(target) == real_new)
    });
    let names_username = body.iter().any(|instruction| {
        instruction.mnemonic() == Mnemonic::Lea
            && instruction.is_ip_rel_memory_operand()
            && templates.contains(&(instruction.ip_rel_memory_address() as usize))
    });

    body.last()
        .is_some_and(|last| last.mnemonic() == Mnemonic::Ret)
        && calls_new
        && names_username
}

fn friend_node_site(image: &MainImage, icons: &platform_icons::Kit) -> Option<FriendNodeSite> {
    let real_new = behind_thunk(image, platform_icons::new_node(icons)?);
    let target_of = |slot: usize| read_word(image, slot).filter(|target| image.is_code(*target));

    let open_dm_sites = image.lea_references(&image.find_data(FRIEND_OPEN_DM_KEY));
    let [open_dm] = open_dm_sites[..] else {
        return None;
    };
    let function = image.function_at(open_dm)?;
    let body = decode(image.code(function.start, function.len())?, function.start);

    let first_call = first_call_of(&body)?;
    let copies_head = body[..first_call.at].iter().any(|instruction| {
        instruction.mnemonic() == Mnemonic::Movups
            && instruction.op1_kind() == OpKind::Memory
            && instruction.memory_base() == Register::RDI
            && instruction.memory_index() == Register::None
            && instruction.memory_displacement64() == 0
    });
    let formatter_at = direct_call_target(&body[first_call.at])?;
    let formatter = until_return(decode(
        image.code(formatter_at, FORMATTER_DECODE)?,
        formatter_at,
    ));
    let friend_templates = image.find_data(FRIEND_ID_TEMPLATE);

    let user_at = copies_head
        .then(|| friend_user_offset(&formatter, &friend_templates))
        .flatten()?;

    let line_templates = image.find_data(NAME_LINE_TEMPLATE);
    let mut line_leas = body.iter().enumerate().filter(|(_, instruction)| {
        instruction.mnemonic() == Mnemonic::Lea
            && instruction.is_ip_rel_memory_operand()
            && line_templates.contains(&(instruction.ip_rel_memory_address() as usize))
    });

    let (line_at, line_lea) = line_leas.next()?;

    if line_leas.next().is_some() {
        return None;
    }

    let line_end = body[line_at..]
        .iter()
        .position(|instruction| {
            instruction.ip() as usize >= line_lea.ip() as usize + FRIEND_LINE_REACH
        })
        .map_or(body.len(), |offset| line_at + offset);
    let after = &body[line_at + 1..line_end];

    let username_templates = image.find_data(USERNAME_TEMPLATE);
    let mut builders = after.iter().enumerate().filter_map(|(at, instruction)| {
        let builder = slot_call(instruction).and_then(target_of)?;
        let builder_body = until_return(decode(
            image.code(builder, USERNAME_BUILDER_DECODE)?,
            builder,
        ));

        is_username_builder(
            &builder_body,
            real_new,
            target_of,
            |target| behind_thunk(image, target),
            &username_templates,
        )
        .then_some((at, instruction.ip() as usize, builder))
    });

    let (call_at, call, builder) = builders.next()?;

    if builders.next().is_some() {
        return None;
    }

    if let Some(wanted) = platform_icons::row_setters_of(icons) {
        let stores: Vec<(u64, u64)> = after[..call_at]
            .iter()
            .filter_map(slot_call)
            .filter_map(target_of)
            .filter_map(|setter| stored_by(image, setter))
            .collect();
        let has_row = wanted
            .into_iter()
            .all(|setter| stored_by(image, setter).is_some_and(|store| stores.contains(&store)));

        if !has_row {
            return None;
        }
    }

    let call_index = line_at + 1 + call_at;
    let friend_slot = spilled_argument_slot(&body, Register::RDI, call_index)?;
    let theme_slot = spilled_argument_slot(&body, Register::RCX, call_index);

    let setup_from = after[..call_at]
        .iter()
        .rposition(|instruction| slot_call(instruction).is_some())
        .map_or(0, |at| at + 1);
    let setup = &after[setup_from..call_at];

    let friend_at = packed_argument_offset(setup, friend_slot)?;
    let theme_at = theme_slot.and_then(|slot| packed_argument_offset(setup, slot));

    Some(FriendNodeSite {
        call,
        builder,
        friend_at,
        user_at,
        theme_at,
    })
}

pub fn profile_id_at(instructions: &[Instruction]) -> Option<usize> {
    let first_call = instructions.iter().position(|instruction| {
        instruction.mnemonic() == Mnemonic::Call && instruction.op0_kind() == OpKind::NearBranch64
    })?;

    let entry = &instructions[..first_call];
    let name = entry
        .iter()
        .find_map(|instruction| {
            (instruction.mnemonic() == Mnemonic::Mov
                && instruction.op1_kind() == OpKind::Register
                && instruction.op1_register() == Register::RSI
                && instruction.op0_kind() == OpKind::Register)
                .then(|| instruction.op0_register())
        })
        .unwrap_or(Register::RSI);

    entry.iter().rev().find_map(|instruction| {
        (instruction.op0_kind() == OpKind::Register && instruction.op0_register() == Register::RSI)
            .then_some(())?;

        match instruction.mnemonic() {
            Mnemonic::Add
                if matches!(
                    instruction.op1_kind(),
                    OpKind::Immediate32to64 | OpKind::Immediate8to64
                ) =>
            {
                Some(instruction.immediate(1) as usize)
            }

            Mnemonic::Lea
                if instruction.memory_base() == name
                    && instruction.memory_index() == Register::None =>
            {
                Some(instruction.memory_displacement64() as usize)
            }

            _ => None,
        }
    })
}

fn profile_site(image: &MainImage) -> Option<ProfileSite> {
    let mut builders: Vec<usize> = image
        .lea_references(&image.find_data(PROFILE_OPEN_NAME))
        .into_iter()
        .filter_map(|lea| {
            let (from, code) = image.code_before(lea, CALL_BEFORE_REACH)?;

            (0..SYNC_TRIES).find_map(|skip| {
                let before = decode(code.get(skip..)?, from + skip);
                let last = before.last()?;

                (last.next_ip() as usize == lea
                    && last.mnemonic() == Mnemonic::Call
                    && last.op0_kind() == OpKind::NearBranch64)
                    .then(|| last.near_branch_target() as usize)
            })
        })
        .collect();

    builders.sort_unstable();
    builders.dedup();

    let [builder] = builders[..] else {
        return None;
    };

    let id_at = profile_id_at(&decode(image.code(builder, PROFILE_KEY_DECODE)?, builder))?;

    Some(ProfileSite { builder, id_at })
}

fn writes(instruction: &Instruction, register: Register) -> bool {
    instruction.op_count() > 0
        && instruction.op0_kind() == OpKind::Register
        && gpr(instruction.op0_register()).is_some_and(|index| gpr(register) == Some(index))
        && !matches!(
            instruction.mnemonic(),
            Mnemonic::Cmp | Mnemonic::Test | Mnemonic::Push
        )
}

fn copied_into(instruction: &Instruction, destination: Register) -> Option<Register> {
    (instruction.mnemonic() == Mnemonic::Mov
        && instruction.op0_kind() == OpKind::Register
        && instruction.op0_register() == destination
        && instruction.op1_kind() == OpKind::Register
        && instruction.op1_register().is_gpr64())
    .then(|| instruction.op1_register())
}

fn last_source(setup: &[Instruction], argument: Register) -> Option<Register> {
    setup
        .iter()
        .rev()
        .find(|instruction| writes(instruction, argument))
        .and_then(|instruction| copied_into(instruction, argument))
}

pub fn key_store(constructor: &[Instruction]) -> Option<usize> {
    let mut stores = constructor.iter().filter_map(|instruction| {
        (instruction.mnemonic() == Mnemonic::Mov
            && instruction.op0_kind() == OpKind::Memory
            && instruction.memory_index() == Register::None
            && instruction.op1_kind() == OpKind::Register
            && instruction.op1_register() == Register::RCX)
            .then(|| usize::try_from(instruction.memory_displacement64()).ok())
            .flatten()
    });

    let at = stores.next()?;

    stores.next().is_none().then_some(at)
}

pub fn card_name_call(
    after: &[Instruction],
    key_at_of: impl Fn(usize) -> Option<usize>,
) -> Option<(usize, usize, usize)> {
    let (constructor_at, key_at) = after.iter().enumerate().find_map(|(at, instruction)| {
        slot_call(instruction)
            .and_then(&key_at_of)
            .map(|key_at| (at, key_at))
    })?;
    let component = last_source(&after[..constructor_at], Register::RDI)?;

    let rest = after.get(constructor_at + 1..)?;
    let call_at = rest
        .iter()
        .position(|instruction| slot_call(instruction).is_some())?;

    let setup = &rest[..call_at];

    let passes_component = last_source(setup, Register::RSI) == Some(component)
        && !setup
            .iter()
            .any(|instruction| writes(instruction, component));

    passes_component
        .then(|| {
            Some((
                rest[call_at].ip() as usize,
                slot_call(&rest[call_at])?,
                key_at,
            ))
        })
        .flatten()
}

fn stores_word(instruction: &Instruction, value: Option<Register>) -> Option<(Register, usize)> {
    (instruction.mnemonic() == Mnemonic::Mov
        && instruction.op0_kind() == OpKind::Memory
        && instruction.memory_index() == Register::None
        && instruction.op1_kind() == OpKind::Register
        && instruction.op1_register().is_gpr64()
        && value.is_none_or(|value| value == instruction.op1_register()))
    .then(|| usize::try_from(instruction.memory_displacement64()).ok())
    .flatten()
    .map(|at| (instruction.memory_base(), at))
}

pub fn inlined_card_name_call(from_name: &[Instruction]) -> Option<(usize, usize, usize)> {
    let name = from_name.first()?.op0_register();
    let call_at = from_name
        .iter()
        .position(|instruction| instruction.mnemonic() == Mnemonic::Call)?;
    let setup = &from_name[1..call_at];

    let (component, name_at) = setup
        .iter()
        .find_map(|instruction| stores_word(instruction, Some(name)))?;
    let passed = component == Register::RSI
        || last_source(setup, Register::RSI).is_some_and(|source| source == component);

    if !passed
        || setup
            .iter()
            .any(|instruction| writes(instruction, component))
    {
        return None;
    }

    let key_at = setup
        .iter()
        .filter_map(|instruction| stores_word(instruction, None))
        .filter(|(base, at)| *base == component && *at > name_at)
        .map(|(_, at)| at)
        .next_back()?;

    Some((
        from_name[call_at].ip() as usize,
        slot_call(&from_name[call_at])?,
        key_at,
    ))
}

fn card_name_site(image: &MainImage) -> Option<CardNameSite> {
    let target_of = |slot: usize| read_word(image, slot).filter(|target| image.is_code(*target));
    let key_at_of = |slot: usize| {
        let constructor = target_of(slot)?;

        key_store(&until_return(decode(
            image.code(constructor, CONSTRUCTOR_DECODE)?,
            constructor,
        )))
    };

    let mut sites: Vec<CardNameSite> = image
        .lea_references(&image.find_data(CARD_NAME_ID))
        .into_iter()
        .filter_map(|lea| {
            let after = decode(image.code(lea, CARD_NAME_REACH)?, lea);
            let (call, slot, key_at) = inlined_card_name_call(&after)
                .or_else(|| card_name_call(after.get(1..)?, key_at_of))?;

            Some(CardNameSite {
                call,
                original: target_of(slot)?,
                key_at,
            })
        })
        .collect();

    sites.sort_unstable_by_key(|site| site.call);
    sites.dedup();

    let [site] = sites[..] else {
        return None;
    };

    Some(site)
}

pub fn copy_size(instructions: &[Instruction]) -> Option<u32> {
    instructions.iter().find_map(|instruction| {
        (instruction.mnemonic() == Mnemonic::Mov
            && instruction.op0_kind() == OpKind::Register
            && instruction.op0_register() == Register::EDX
            && instruction.op1_kind() == OpKind::Immediate32)
            .then(|| instruction.immediate32())
    })
}

pub fn centre_pattern(store: (u64, u64), size: u32) -> Option<Pattern> {
    let (offset, value) = store;
    let offset = u32::try_from(offset).ok()?.to_le_bytes();
    let size = size.to_le_bytes();

    format!(
        "{CENTRE_SETTER} c6 80 {} {value:02x} ba {}",
        hex_bytes(&offset),
        hex_bytes(&size)
    )
    .parse()
    .ok()
}

fn hex_bytes(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<Vec<_>>()
        .join(" ")
}

fn items_centre(image: &MainImage, button: &ButtonKit, view: &ViewKit) -> Option<usize> {
    let store = stored_by(image, button.centring[CENTRE_SETTER_AT])?;
    let size = copy_size(&decode(
        image.code(view.picks.child, CALLEE_DECODE)?,
        view.picks.child,
    ))?;

    image
        .find_all(&centre_pattern(store, size)?)
        .first()
        .copied()
}

pub fn publish(kit: Kit) {
    let _ = KIT.set(kit);
}

pub fn publish_places(places: Places) {
    let _ = PLACES.set(places);
}

pub fn resolve_dm(image: &MainImage, view: ViewKit) -> Option<ChildSite> {
    let convert = first_slot_target(image, view.picks.child).part("convert")?;

    child_site(image, &DM_ANCHOR, &view, convert).part("dm name")
}

pub fn resolve_friends(
    image: &MainImage,
    view: Option<ViewKit>,
    has_button: bool,
    icons: Option<&platform_icons::Kit>,
) -> Option<FriendSite> {
    let saved = parts::take_lost();
    let gpui = view
        .filter(|_| has_button)
        .and_then(|view| {
            let convert = first_slot_target(image, view.picks.child)?;

            child_site(image, &FRIEND_ANCHOR, &view, convert)
        })
        .map(FriendSite::Child);
    let gpui_lost = parts::take_lost();

    for item in saved {
        parts::lose(item);
    }

    if gpui.is_some() {
        return gpui;
    }

    if let Some(node) = icons
        .and_then(|icons| friend_node_site(image, icons))
        .map(FriendSite::Node)
    {
        return Some(node);
    }

    for item in gpui_lost {
        parts::lose(item);
    }

    None.part("friends page name")
}

pub fn resolve_profile(image: &MainImage) -> Option<ProfileSite> {
    profile_site(image).part("profile name")
}

pub fn resolve_active_now(image: &MainImage) -> Option<CardNameSite> {
    card_name_site(image).part("active now name")
}

pub fn places_from(
    dm: Option<ChildSite>,
    friends: Option<FriendSite>,
    profile: Option<ProfileSite>,
    card_name: Option<CardNameSite>,
) -> Places {
    Places {
        dm,
        friends,
        profile,
        card_name,
    }
}

pub fn resolve(
    image: &MainImage,
    view: ViewKit,
    button: Option<ButtonKit>,
    scale: Option<UiScale>,
) -> Option<Kit> {
    let names = icon_names(image).part("names")?;
    let button = button.part("button")?;

    Some(Kit {
        view,
        button,
        svg_into_any: first_slot_target(image, button.child)?,
        scale,
        centre: items_centre(image, &button, &view),
        icons: PLATFORM_ICONS.map(|name| icon_index(names, name)),
    })
}

pub fn avatar_builder(image: &MainImage, places: Places) -> Option<usize> {
    let friend_child = match places.friends {
        Some(FriendSite::Child(site)) => Some(site),
        _ => None,
    };
    let slot = places.dm.or(friend_child).map(|site| site.avatar_slot)?;

    read_word(image, slot).filter(|target| image.is_code(*target))
}

fn kit() -> Option<&'static Kit> {
    KIT.get()
}

fn places() -> Option<&'static Places> {
    PLACES.get()
}

fn icon_element(kit: &Kit, icon: u16, colour: u32, out: *mut u8) {
    let button = kit.button;

    let mut svg = Scratch::new();
    let mut spare = Scratch::new();

    let scale = kit.scale.map_or(UNSCALED, UiScale::read);
    let path = function::<IconPathFn>(button.icon_path)(u32::from(icon));

    function::<MakeFn>(button.svg)(svg.at(), button.svg_location as *const c_void);
    function::<PathFn>(button.path)(spare.at(), svg.at(), path.ptr, path.len);
    function::<SizeFn>(button.svg_size)(svg.at(), spare.at(), scale * ICON_PIXELS);
    function::<ColourFn>(button.colour)(spare.at(), svg.at(), colour);
    function::<RestyleFn>(kit.svg_into_any)(out, spare.at());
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

fn icon_cell(kit: &Kit, icon: u16, colour: u32, out: *mut u8) {
    let picks = kit.view.picks;

    let mut icon_any = Scratch::new();
    let mut first = Scratch::new();
    let mut second = Scratch::new();

    icon_element(kit, icon, colour, icon_any.at());
    row(kit, &mut first, &mut second);

    if let Some(flex) = kit.view.flex {
        function::<RestyleFn>(flex.gutter)(second.at(), first.at());
        std::mem::swap(&mut first, &mut second);
        flex.padding
            .write_rems(first.at(), [0.0, 0.0, 0.0, ICON_GAP_REMS]);
    }

    function::<ChildFn>(picks.child)(second.at(), first.at(), icon_any.at());
    function::<RestyleFn>(kit.view.into_any)(out, second.at());
}

fn row_with_icons(kit: &Kit, name: *mut u8, platforms: u8) -> Box<Scratch> {
    let picks = kit.view.picks;

    let mut current = Scratch::new();
    let mut spare = Scratch::new();

    row(kit, &mut current, &mut spare);
    function::<ChildFn>(picks.child)(spare.at(), current.at(), name);
    std::mem::swap(&mut current, &mut spare);

    for (platform, status) in statuses(platforms) {
        let Some(icon) = kit.icons[platform] else {
            continue;
        };

        let mut cell = Scratch::new();

        icon_cell(kit, icon, status_colour(status), cell.at());
        function::<ChildFn>(picks.child)(spare.at(), current.at(), cell.at());
        std::mem::swap(&mut current, &mut spare);
    }

    current
}

fn wrap(kit: &Kit, name: *mut u8, platforms: u8, out: *mut u8) {
    let mut row = row_with_icons(kit, name, platforms);

    function::<RestyleFn>(kit.view.into_any)(out, row.at());
}

fn child_site_of(places: &Places, index: usize) -> Option<ChildSite> {
    match index {
        0 => places.dm,
        1 => match places.friends {
            Some(FriendSite::Child(site)) => Some(site),
            _ => None,
        },
        _ => None,
    }
}

fn wrapped_child(index: usize, element: *mut u8, frame: *const u8) -> Option<Box<Scratch>> {
    let kit = kit()?;
    let site = child_site_of(places()?, index)?;
    let anchor = ANCHORS[index];

    if !shows(anchor.place) {
        return None;
    }

    let key = unsafe { frame.add(site.key_slot).cast::<u64>().read_unaligned() };

    let platforms = platforms_of(key);

    if platforms == 0 {
        return None;
    }

    let mut wrapped = Scratch::new();

    wrap(kit, element, platforms, wrapped.at());

    Some(wrapped)
}

extern "C-unwind" fn child_detour(
    out: *mut u8,
    parent: *mut u8,
    element: *mut u8,
    index: usize,
    frame: *const u8,
) -> *mut u8 {
    let original = CHILD_ORIGINALS[index].get();

    let mut wrapped =
        catch_unwind(AssertUnwindSafe(|| wrapped_child(index, element, frame))).unwrap_or_default();
    let element = wrapped.as_mut().map_or(element, |wrapped| wrapped.at());

    original(out, parent, element)
}

static CHILD_ORIGINALS: [Original<ChildFn>; CHILD_SITES] = [const { Original::new() }; CHILD_SITES];

frame_entry!(dm_entry, ["xor ecx, ecx"], r8, child_detour);

frame_entry!(friend_entry, ["mov ecx, 1"], r8, child_detour);

fn friend_node_platforms(args: *const u8) -> u8 {
    let Some(FriendSite::Node(site)) = places().and_then(|places| places.friends) else {
        return 0;
    };

    if let Some(theme_at) = site.theme_at {
        let theme = unsafe { args.add(theme_at).cast::<*const u8>().read_unaligned() };

        remember_theme_colours(theme);
    }

    if !shows(Place::FriendsPage) {
        return 0;
    }

    let friend = unsafe {
        args.add(site.friend_at)
            .cast::<*const u8>()
            .read_unaligned()
    };

    if friend.is_null() {
        return 0;
    }

    let user = unsafe { friend.add(site.user_at).cast::<u64>().read_unaligned() };

    platforms_of(user)
}

extern "C-unwind" fn friend_node_detour(node: u64, args: *const u8) -> u64 {
    let original = FRIEND_NODE_ORIGINAL.get();

    let platforms = catch_unwind(AssertUnwindSafe(|| friend_node_platforms(args))).unwrap_or(0);
    let node = original(node, args);

    if platforms == 0 {
        return node;
    }

    catch_unwind(AssertUnwindSafe(|| append_platform_row(node, platforms))).unwrap_or(node)
}

fn profile_platforms(name: *const u8) -> u8 {
    let Some(site) = places().and_then(|places| places.profile) else {
        return 0;
    };

    if !shows(Place::Profiles) {
        return 0;
    }

    let user = unsafe {
        name.add(site.id_at + ID_KEY_AT)
            .cast::<u64>()
            .read_unaligned()
    };

    platforms_of(user)
}

extern "C-unwind" fn profile_detour(
    out: *mut u8,
    name: *mut u8,
    third: usize,
    fourth: usize,
    fifth: usize,
    sixth: usize,
) -> *mut u8 {
    let original = PROFILE_ORIGINAL.get();

    let platforms = catch_unwind(AssertUnwindSafe(|| profile_platforms(name))).unwrap_or(0);

    let built = original(out, name, third, fourth, fifth, sixth);

    if platforms != 0
        && let Some(kit) = kit()
    {
        let _ = catch_unwind(AssertUnwindSafe(|| wrap(kit, out, platforms, out)));
    }

    built
}

fn card_platforms(component: *const u8) -> u8 {
    let Some(site) = places().and_then(|places| places.card_name) else {
        return 0;
    };

    if !shows(Place::ActiveNow) {
        return 0;
    }

    let user = unsafe { component.add(site.key_at).cast::<u64>().read_unaligned() };

    platforms_of(user)
}

extern "C-unwind" fn card_name_detour(
    out: *mut u8,
    component: *mut u8,
    third: usize,
    fourth: usize,
) -> *mut u8 {
    let original = CARD_NAME_ORIGINAL.get();

    let platforms = catch_unwind(AssertUnwindSafe(|| card_platforms(component))).unwrap_or(0);

    let built = original(out, component, third, fourth);

    if platforms != 0
        && let Some(kit) = kit()
    {
        let _ = catch_unwind(AssertUnwindSafe(|| wrap(kit, out, platforms, out)));
    }

    built
}

pub struct ListPlatforms<const INDEX: usize>;

impl<const INDEX: usize> Hook for ListPlatforms<INDEX> {
    fn id(&self) -> &'static str {
        ["dm-list-platforms", "friends-page-platforms"][INDEX]
    }

    fn summary(&self) -> &'static str {
        [
            "draws the other person's platforms as icons after their name in the Direct Messages \
             list (Platform Indicators)",
            "draws people's platforms as icons after their name on the Friends page (Platform \
             Indicators)",
        ][INDEX]
    }

    fn requires(&self) -> &'static [Need] {
        &[Need::Kit(KitId::PlatformBadges)]
    }

    fn locate(&self, _image: &MainImage, kits: &Kits, _found: &mut Found) -> Located {
        match INDEX {
            0 => kits
                .dm_list
                .part("dm name")
                .map_or(Located::NotFound, |site| Located::At(site.call)),

            1 => match kits.friends_page.part("friends page name") {
                Some(FriendSite::Child(site)) if kits.platform_badges.is_some() => {
                    Located::At(site.call)
                }

                Some(FriendSite::Node(site)) if kits.platform_icons.is_some() => {
                    Located::At(site.call)
                }

                _ => Located::NotFound,
            },

            _ => Located::NotFound,
        }
    }

    unsafe fn install(
        &self,
        target: *mut u8,
        _kits: &Kits,
        _found: &Found,
    ) -> Result<InlineHook, HookError> {
        let Some(places) = places() else {
            return Err(HookError::Unresolved { ip: target as u64 });
        };

        let installed = match INDEX {
            0 => {
                let Some(site) = places.dm else {
                    return Err(HookError::Unresolved { ip: target as u64 });
                };

                CHILD_ORIGINALS[0].set(site.original);

                unsafe { InlineHook::redirect_call(target, dm_entry as *const u8) }?
            }

            1 => match places.friends {
                Some(FriendSite::Child(site)) => {
                    CHILD_ORIGINALS[1].set(site.original);

                    unsafe { InlineHook::redirect_call(target, friend_entry as *const u8) }?
                }

                Some(FriendSite::Node(site)) => {
                    FRIEND_NODE_ORIGINAL.set(site.builder);

                    unsafe { InlineHook::redirect_call(target, friend_node_detour as *const u8) }?
                }

                None => return Err(HookError::Unresolved { ip: target as u64 }),
            },

            _ => return Err(HookError::Unresolved { ip: target as u64 }),
        };

        refresh_in_background();

        Ok(installed)
    }
}

pub struct ProfilePlatforms;

impl Hook for ProfilePlatforms {
    fn id(&self) -> &'static str {
        "profile-platforms"
    }

    fn summary(&self) -> &'static str {
        "draws people's platforms as icons after their name on profile popouts and full profiles \
         (Platform Indicators)"
    }

    fn requires(&self) -> &'static [Need] {
        &[Need::Kit(KitId::PlatformBadges)]
    }

    fn locate(&self, _image: &MainImage, kits: &Kits, _found: &mut Found) -> Located {
        kits.profile_name
            .part("profile name")
            .map_or(Located::NotFound, |site| Located::At(site.builder))
    }

    unsafe fn install(
        &self,
        target: *mut u8,
        _kits: &Kits,
        _found: &Found,
    ) -> Result<InlineHook, HookError> {
        if places().and_then(|places| places.profile).is_none() {
            return Err(HookError::Unresolved { ip: target as u64 });
        }

        let installed = unsafe {
            InlineHook::install_with(target, profile_detour as *const u8, |trampoline| {
                PROFILE_ORIGINAL.set(trampoline as usize);
            })
        }?;

        refresh_in_background();

        Ok(installed)
    }
}

pub struct ActiveNowPlatforms;

impl Hook for ActiveNowPlatforms {
    fn id(&self) -> &'static str {
        "active-now-platforms"
    }

    fn summary(&self) -> &'static str {
        "draws people's platforms as icons after their name on the Active Now cards (Platform \
         Indicators)"
    }

    fn requires(&self) -> &'static [Need] {
        &[Need::Kit(KitId::PlatformBadges)]
    }

    fn locate(&self, _image: &MainImage, kits: &Kits, _found: &mut Found) -> Located {
        kits.active_now
            .part("active now name")
            .map_or(Located::NotFound, |site| Located::At(site.call))
    }

    unsafe fn install(
        &self,
        target: *mut u8,
        _kits: &Kits,
        _found: &Found,
    ) -> Result<InlineHook, HookError> {
        let Some(site) = places().and_then(|places| places.card_name) else {
            return Err(HookError::Unresolved { ip: target as u64 });
        };

        CARD_NAME_ORIGINAL.set(site.original);

        let installed =
            unsafe { InlineHook::redirect_call(target, card_name_detour as *const u8) }?;

        refresh_in_background();

        Ok(installed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bytes(hex: &str) -> Vec<u8> {
        hex.split_whitespace()
            .map(|byte| u8::from_str_radix(byte, 16).unwrap())
            .collect()
    }

    #[test]
    fn a_profile_name_keeps_its_id_where_the_builder_clones_it_from() {
        const AT: usize = 0x0b72_032e;

        let code = bytes(
            "55 41 57 41 56 41 55 41 54 53 48 81 ec 68 08 00 00 45 89 c6 48 89 54 24 10 49 89 f5 \
             48 89 7c 24 18 4c 8b 39 4d 85 ff 0f 95 c0 89 44 24 0c 48 8d 86 b0 01 00 00 48 8d 54 \
             24 58 48 89 42 f8 0f 10 01 0f 10 49 10 0f 11 02 0f 11 4a 10 48 81 c6 80 01 00 00 b3 \
             01 48 8d bc 24 30 01 00 00 41 b4 01 48 89 74 24 48 e8 30 43 1a 00",
        );

        assert_eq!(profile_id_at(&decode(&code, AT)), Some(0x180));
    }

    #[test]
    fn a_profile_names_id_may_be_addressed_through_its_kept_copy() {
        let code = bytes(
            "48 83 ec 78 49 89 f5 48 8d 96 b4 01 00 00 48 8d b4 24 90 00 00 00 48 89 56 f8 49 8d \
             b5 80 01 00 00 48 89 74 24 78 e8 7d a3 19 00",
        );

        assert_eq!(profile_id_at(&decode(&code, 0x0bbb_82b8)), Some(0x180));
    }

    const CARD_NAME_SITE: &str = "48 8d 35 c8 46 00 f5 6a 0f 5a 4c 89 e1 e8 a5 b9 f3 ff 48 8b 84 24 a0 01 00 \
         00 48 89 84 24 50 15 00 00 0f 28 84 24 90 01 00 00 0f 29 84 24 40 15 00 00 4c 89 ef 48 89 de \
         48 89 ea 4c 89 e1 6a 14 41 58 6a 01 41 59 ff 15 ff 5d ef 0b 48 8d bc 24 40 02 00 00 4c 89 ee \
         48 8d 54 24 40 48 8b 4c 24 30 ff 15 7c 5c ee 0b";
    const CARD_NAME_LEA: usize = 0x0ca9_92d5;
    const CARD_NAME_CALL: usize = 0x0ca9_9336;
    const CONSTRUCTOR_SLOT: usize = 0x1898_f120;
    const ELEMENT_SLOT: usize = 0x1897_efb8;
    const CONSTRUCTOR: &str = "48 89 f8 8b 7c 24 08 4c 8b 52 10 4c 89 90 a0 00 00 00 0f 10 02 0f 11 80 90 00 \
         00 00 0f 10 06 0f 10 4e 10 0f 11 40 68 0f 11 48 78 48 8b 56 20 48 89 90 88 00 00 00 48 89 88 \
         a8 00 00 00 48 83 20 00 66 44 89 80 b0 00 00 00 44 89 48 60 89 78 64 c6 80 b2 00 00 00 00 48 \
         83 48 10 ff c3";

    fn constructor_key(slot: usize) -> Option<usize> {
        (slot == CONSTRUCTOR_SLOT)
            .then(|| key_store(&until_return(decode(&bytes(CONSTRUCTOR), 0x0ff2_d920))))
            .flatten()
    }

    #[test]
    fn the_active_now_name_is_keyed_by_the_user_its_component_holds() {
        let code = bytes(CARD_NAME_SITE);

        let after = decode(&code, CARD_NAME_LEA);

        assert_eq!(
            card_name_call(&after[1..], constructor_key),
            Some((CARD_NAME_CALL, ELEMENT_SLOT, 0xa8))
        );
        assert_eq!(card_name_call(&after[1..], |_| None), None);
    }

    #[test]
    fn an_active_now_name_may_be_filled_in_place() {
        const AT: usize = 0x0ce4_65dd;

        let code = bytes(
            "48 8d 05 b5 70 c4 f4 48 89 86 80 00 00 00 48 c7 86 88 00 00 00 0f 00 00 00 48 8b 44 \
             24 40 48 89 86 a8 00 00 00 48 c7 06 00 00 00 00 66 c7 86 b0 00 00 00 14 00 48 8d bc \
             24 c8 00 00 00 48 8d 54 24 28 4c 89 e9 ff 15 9a d3 77 0e",
        );
        let called_first = bytes("48 8d 05 b5 70 c4 f4 ff 15 9a d3 77 0e");

        let call = AT + code.len() - 6;

        assert_eq!(
            inlined_card_name_call(&decode(&code, AT)),
            Some((call, call + 6 + 0x0e77_d39a, 0xa8))
        );
        assert_eq!(inlined_card_name_call(&decode(&called_first, AT)), None);
    }

    #[test]
    fn an_active_now_component_moved_away_before_the_build_is_not_taken() {
        let mut code = bytes(CARD_NAME_SITE);
        let build_setup = CARD_NAME_CALL - CARD_NAME_LEA - 0x15;

        code.splice(build_setup..build_setup, bytes("4d 31 ed"));

        let after = decode(&code, CARD_NAME_LEA);

        assert_eq!(card_name_call(&after[1..], constructor_key), None);
    }

    #[test]
    fn the_centring_setter_is_found_by_the_byte_it_stores_and_the_size_it_copies() {
        let setter = bytes(
            "41 56 53 50 48 89 f3 49 89 fe 48 89 f7 ff 15 b5 22 b2 04 c6 80 79 02 00 00 04 ba 88 \
             00 00 00 4c 89 f7 48 89 de ff 15 cd 56 b1 04",
        );

        let instructions = decode(&setter, 0x13dd_8d90);

        assert_eq!(copy_size(&instructions), Some(0x88));
        assert_eq!(
            centre_pattern((0x279, 4), 0x88).unwrap().find_all(&setter),
            [0]
        );
        assert!(
            centre_pattern((0x277, 1), 0x88)
                .unwrap()
                .find_all(&setter)
                .is_empty()
        );
    }

    #[test]
    fn the_dm_key_is_the_user_its_avatar_is_drawn_for() {
        const AT: usize = 0x0b96_23a4;
        const AVATAR_SLOT: usize = 0x1891_3588;

        let code = bytes(
            "48 83 ec 30 48 8b 74 24 60 48 89 74 24 28 48 89 54 24 20 48 89 44 24 18 44 0f b6 f9 \
             44 89 7c 24 08 83 64 24 10 00 c7 04 24 03 00 00 00 48 8d bc 24 40 01 00 00 b0 01 89 \
             44 24 6c 48 8b b4 24 b0 00 00 00 31 d2 49 89 e8 49 89 d9 ff 15 93 11 fb 0c 48 83 c4 \
             30",
        );

        let leading = decode(&code, AT);

        assert_eq!(
            avatar_call(&leading, |slot| slot == AVATAR_SLOT),
            Some((AVATAR_SLOT, 0x80))
        );
        assert_eq!(avatar_call(&leading, |_| false), None);
    }

    #[test]
    fn the_dm_avatar_may_take_its_stack_arguments_by_push() {
        const AT: usize = 0x0b63_499f;
        const AVATAR_SLOT: usize = 0x19db_de70;

        let code = bytes(
            "48 8d bc 24 90 06 00 00 48 8b b4 24 80 00 00 00 31 d2 49 89 d8 49 89 e9 ff 74 24 28 \
             41 52 50 6a 00 41 54 6a 03 b0 01 89 44 24 78 ff 15 a0 94 78 0e 48 83 c4 30",
        );

        assert_eq!(
            avatar_call(&decode(&code, AT), |slot| slot == AVATAR_SLOT),
            Some((AVATAR_SLOT, 0x80))
        );
    }

    #[test]
    fn a_call_whose_rdx_is_set_after_the_xor_is_not_the_avatar() {
        let code = bytes(
            "48 8b b4 24 80 00 00 00 31 d2 ba 80 01 00 00 48 8d bc 24 90 06 00 00 ff 15 00 01 00 00",
        );

        assert_eq!(avatar_call(&decode(&code, 0x1000), |_| true), None);
    }

    #[test]
    fn the_sysv_avatar_builder_requires_six_register_and_six_stack_arguments() {
        let sysv = bytes(
            "55 41 57 41 56 41 55 41 54 53 48 81 ec f8 01 00 00 4d 89 ce 4d 89 c5 49 89 cc 48 89 \
             d5 48 89 f3 49 89 ff 48 8b bc 24 58 02 00 00 ff 15 00 01 00 00 ff b4 24 58 02 00 00 \
             ff b4 24 58 02 00 00 ff b4 24 58 02 00 00 41 52 41 53 41 57 4c 8b 7c 24 38 ff 90 f0 \
             02 00 00 48 83 c4 30",
        );
        let five_pushes = bytes(
            "55 41 57 41 56 41 55 41 54 53 48 81 ec f8 01 00 00 4d 89 ce 4d 89 c5 49 89 cc 48 89 \
             d5 48 89 f3 49 89 ff 48 8b bc 24 58 02 00 00 ff 15 00 01 00 00 ff b4 24 58 02 00 00 \
             ff b4 24 58 02 00 00 41 52 41 53 41 57 ff 90 f0 02 00 00 48 83 c4 30",
        );
        let drops_r9 = bytes(
            "55 41 57 41 56 41 55 41 54 53 48 81 ec f8 01 00 00 4d 89 c5 49 89 cc 48 89 d5 48 89 \
             f3 49 89 ff 48 8b bc 24 58 02 00 00 ff 15 00 01 00 00 ff b4 24 58 02 00 00 ff b4 24 \
             58 02 00 00 ff b4 24 58 02 00 00 41 52 41 53 41 57 ff 90 f0 02 00 00 48 83 c4 30",
        );

        assert_eq!(is_avatar_builder(&decode(&sysv, 0x1000)), cfg!(unix));
        assert!(!is_avatar_builder(&decode(&five_pushes, 0x1000)));
        assert!(!is_avatar_builder(&decode(&drops_r9, 0x1000)));
    }

    #[test]
    fn a_spilled_argument_is_tracked_across_calls_until_it_is_overwritten() {
        let kept = decode(
            &bytes(
                "48 89 4c 24 50 48 89 fb e8 00 01 00 00 48 89 5c 24 40 48 8b 54 24 40 48 8b 4c 24 \
                 50",
            ),
            0x1000,
        );
        let overwritten = decode(
            &bytes("48 89 4c 24 50 48 89 44 24 50 48 8b 4c 24 50"),
            0x1000,
        );
        let caller_saved_clobbered =
            decode(&bytes("48 89 f8 e8 00 01 00 00 48 89 44 24 40"), 0x1000);

        assert_eq!(
            spilled_argument_slot(&kept, Register::RDI, kept.len()),
            Some(0x40)
        );
        assert_eq!(
            spilled_argument_slot(&kept, Register::RCX, kept.len()),
            Some(0x50)
        );
        assert_eq!(
            spilled_argument_slot(&overwritten, Register::RCX, overwritten.len()),
            None
        );
        assert_eq!(
            spilled_argument_slot(
                &caller_saved_clobbered,
                Register::RDI,
                caller_saved_clobbered.len()
            ),
            None
        );
    }

    #[test]
    fn the_friend_formatter_and_packed_args_give_the_user_and_theme_offsets() {
        let formatter = decode(
            &bytes("48 8b 06 48 89 e1 48 89 01 48 8d 35 00 01 00 00"),
            0x1000,
        );
        let template = 0x1010 + 0x100;

        assert_eq!(friend_user_offset(&formatter, &[template]), Some(0));
        assert_eq!(friend_user_offset(&formatter, &[template + 1]), None);

        let setup = decode(
            &bytes("48 8b 54 24 40 48 8d b4 24 00 01 00 00 48 89 56 10 48 8b 4c 24 50 48 89 4e 28"),
            0x1000,
        );
        let clobbered = decode(
            &bytes("48 8b 54 24 40 31 d2 48 8d b4 24 00 01 00 00 48 89 56 10"),
            0x1000,
        );

        assert_eq!(packed_argument_offset(&setup, 0x40), Some(0x10));
        assert_eq!(packed_argument_offset(&setup, 0x50), Some(0x28));
        assert_eq!(packed_argument_offset(&setup, 0x60), None);
        assert_eq!(packed_argument_offset(&clobbered, 0x40), None);
    }

    #[test]
    fn the_username_builder_calls_new_and_names_the_username_template() {
        let builder = decode(&bytes("ff 15 00 01 00 00 48 8d 35 00 02 00 00 c3"), 0x1000);
        let new_slot = 0x1006 + 0x100;
        let template = 0x100d + 0x200;
        let target_of = |slot| (slot == new_slot).then_some(0x2000);

        assert!(is_username_builder(
            &builder,
            0x3000,
            target_of,
            |target| if target == 0x2000 { 0x3000 } else { target },
            &[template],
        ));
        assert!(!is_username_builder(
            &builder,
            0x3000,
            target_of,
            |target| target,
            &[template],
        ));
        assert!(!is_username_builder(
            &builder,
            0x3000,
            target_of,
            |target| if target == 0x2000 { 0x3000 } else { target },
            &[template + 1],
        ));
    }
}
