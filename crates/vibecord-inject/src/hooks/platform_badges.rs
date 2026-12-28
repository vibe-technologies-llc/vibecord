use std::{
    collections::HashSet,
    ffi::c_void,
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{
        OnceLock,
        atomic::{AtomicUsize, Ordering},
    },
};

use iced_x86::{Instruction, Mnemonic, OpKind, Register};

use super::{
    asm::{decode, decode_up_to, function, gpr, is_stack_read, read_word, slot_call, until_return},
    kits::{KitId, Kits},
    platform_icons::{PLATFORM_ICONS, UiScale, crown_call, stored_by},
    platforms::{
        PLATFORM_COUNT, Place, platforms_of, refresh_in_background, shows, status_colour, statuses,
    },
    settings_icon::{icon_index, icon_names},
    settings_view::ViewKit,
    silent_typing_button::ButtonKit,
};
use crate::{
    hook::{HookError, InlineHook},
    image::{Located, MainImage},
    parts::Part,
    registry::{Found, Hook, Need},
    scan::Pattern,
};

const ANCHORS: [Anchor; CHILD_SITES] = [
    Anchor {
        text: b"dm-name-box",
        shared_with: b"friend-row-name",
        avatar_before: 0x4000,
        parent: Parent::Div,
        place: Place::DmList,
    },
    Anchor {
        text: b"friend-row-name",
        shared_with: b"dm-name-box",
        avatar_before: 0xa000,
        parent: Parent::Other,
        place: Place::FriendsPage,
    },
];
const CHILD_SITES: usize = 2;
const PROFILE_OPEN_NAME: &[u8] = b"profile-open-name";
const CARD_NAME_ID: &[u8] = b"active-now-name";
const CARD_NAME_REACH: usize = 0x100;
const CONSTRUCTOR_DECODE: usize = 0x80;
const ANCHOR_REACH: usize = 0x1000;
const SHARED_BEFORE: usize = 0x10000;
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
const SCRATCH_BYTES: usize = 0x1000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Parent {
    Div,
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Anchor {
    text: &'static [u8],
    shared_with: &'static [u8],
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
    sites: [Option<ChildSite>; CHILD_SITES],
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
    sites: [Option<ChildSite>; CHILD_SITES],
    profile: Option<ProfileSite>,
    card_name: Option<CardNameSite>,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct IconPath {
    ptr: *const u8,
    len: usize,
}

#[repr(C, align(16))]
struct Scratch([u8; SCRATCH_BYTES]);

type MakeFn = extern "C-unwind" fn(*mut u8, *const c_void) -> *mut u8;
type RestyleFn = extern "C-unwind" fn(*mut u8, *mut u8) -> *mut u8;
type ChildFn = extern "C-unwind" fn(*mut u8, *mut u8, *mut u8) -> *mut u8;
type IconPathFn = extern "C-unwind" fn(u32) -> IconPath;
type PathFn = extern "C-unwind" fn(*mut u8, *mut u8, *const u8, usize) -> *mut u8;
type SizeFn = extern "C-unwind" fn(*mut u8, *mut u8, f32) -> *mut u8;
type ColourFn = extern "C-unwind" fn(*mut u8, *mut u8, u32) -> *mut u8;
type ProfileFn = extern "C-unwind" fn(*mut u8, *mut u8, usize, usize, usize, usize) -> *mut u8;
type ElementFn = extern "C-unwind" fn(*mut u8, *mut u8, usize, usize) -> *mut u8;

static KIT: OnceLock<Kit> = OnceLock::new();
static PROFILE_ORIGINAL: AtomicUsize = AtomicUsize::new(0);
static CARD_NAME_ORIGINAL: AtomicUsize = AtomicUsize::new(0);

impl Scratch {
    fn new() -> Box<Self> {
        Box::new(Self([0; SCRATCH_BYTES]))
    }

    fn at(&mut self) -> *mut u8 {
        self.0.as_mut_ptr()
    }
}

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

fn slots_near(image: &MainImage, text: &[u8]) -> HashSet<usize> {
    image
        .lea_references(&image.find_data(text))
        .into_iter()
        .filter_map(|lea| decode_up_to(image, lea, SHARED_BEFORE))
        .flatten()
        .filter_map(|instruction| slot_call(&instruction))
        .collect()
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

            let shared = slots_near(image, anchor.shared_with);
            let mut leading = decode_up_to(image, lea, anchor.avatar_before)?;

            leading.extend_from_slice(&after[..at]);

            let (avatar_slot, key_slot) = avatar_call(&leading, |slot| shared.contains(&slot))?;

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

pub fn resolve_places(image: &MainImage, view: ViewKit) -> Option<Places> {
    let convert = first_slot_target(image, view.picks.child).part("convert")?;

    Some(Places {
        sites: ANCHORS.map(|anchor| child_site(image, &anchor, &view, convert)),
        profile: profile_site(image),
        card_name: card_name_site(image),
    })
}

pub fn resolve(
    image: &MainImage,
    places: Option<Places>,
    view: ViewKit,
    button: Option<ButtonKit>,
    scale: Option<UiScale>,
) -> Option<Kit> {
    let places = places.part("places")?;
    let names = icon_names(image).part("names")?;
    let button = button.part("button")?;

    Some(Kit {
        view,
        button,
        svg_into_any: first_slot_target(image, button.child)?,
        scale,
        centre: items_centre(image, &button, &view),
        icons: PLATFORM_ICONS.map(|name| icon_index(names, name)),
        sites: places.sites,
        profile: places.profile,
        card_name: places.card_name,
    })
}

pub fn avatar_builder(image: &MainImage, places: Places) -> Option<usize> {
    let slot = places
        .sites
        .iter()
        .flatten()
        .map(|site| site.avatar_slot)
        .next()?;

    read_word(image, slot).filter(|target| image.is_code(*target))
}

fn kit() -> Option<&'static Kit> {
    KIT.get()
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

fn wrapped_child(index: usize, element: *mut u8, frame: *const u8) -> Option<Box<Scratch>> {
    let kit = kit()?;
    let site = kit.sites[index]?;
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
    let original = function::<ChildFn>(CHILD_ORIGINALS[index].load(Ordering::Acquire));

    let mut wrapped =
        catch_unwind(AssertUnwindSafe(|| wrapped_child(index, element, frame))).unwrap_or_default();
    let element = wrapped.as_mut().map_or(element, |wrapped| wrapped.at());

    original(out, parent, element)
}

static CHILD_ORIGINALS: [AtomicUsize; CHILD_SITES] = [AtomicUsize::new(0), AtomicUsize::new(0)];

#[unsafe(naked)]
extern "C" fn dm_entry() {
    std::arch::naked_asm!(
        "xor ecx, ecx",
        "lea r8, [rsp + 8]",
        "jmp {detour}",
        detour = sym child_detour,
    )
}

#[unsafe(naked)]
extern "C" fn friend_entry() {
    std::arch::naked_asm!(
        "mov ecx, 1",
        "lea r8, [rsp + 8]",
        "jmp {detour}",
        detour = sym child_detour,
    )
}

fn profile_platforms(name: *const u8) -> u8 {
    let Some(site) = kit().and_then(|kit| kit.profile) else {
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
    let original = function::<ProfileFn>(PROFILE_ORIGINAL.load(Ordering::Acquire));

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
    let Some(site) = kit().and_then(|kit| kit.card_name) else {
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
    let original = function::<ElementFn>(CARD_NAME_ORIGINAL.load(Ordering::Acquire));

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
        kits.platform_badges
            .and_then(|kit| kit.sites[INDEX])
            .map_or(Located::NotFound, |site| Located::At(site.call))
    }

    unsafe fn install(
        &self,
        target: *mut u8,
        _kits: &Kits,
        _found: &Found,
    ) -> Result<InlineHook, HookError> {
        let Some(site) = kit().and_then(|kit| kit.sites[INDEX]) else {
            return Err(HookError::Unresolved { ip: target as u64 });
        };

        CHILD_ORIGINALS[INDEX].store(site.original, Ordering::Release);

        let entry = [dm_entry as *const u8, friend_entry as *const u8][INDEX];
        let installed = unsafe { InlineHook::redirect_call(target, entry) }?;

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
        kits.platform_badges
            .and_then(|kit| kit.profile)
            .map_or(Located::NotFound, |site| Located::At(site.builder))
    }

    unsafe fn install(
        &self,
        target: *mut u8,
        _kits: &Kits,
        _found: &Found,
    ) -> Result<InlineHook, HookError> {
        if kit().and_then(|kit| kit.profile).is_none() {
            return Err(HookError::Unresolved { ip: target as u64 });
        }

        let installed = unsafe {
            InlineHook::install_with(target, profile_detour as *const u8, |trampoline| {
                PROFILE_ORIGINAL.store(trampoline as usize, Ordering::Release);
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
        kits.platform_badges
            .and_then(|kit| kit.card_name)
            .map_or(Located::NotFound, |site| Located::At(site.call))
    }

    unsafe fn install(
        &self,
        target: *mut u8,
        _kits: &Kits,
        _found: &Found,
    ) -> Result<InlineHook, HookError> {
        let Some(site) = kit().and_then(|kit| kit.card_name) else {
            return Err(HookError::Unresolved { ip: target as u64 });
        };

        CARD_NAME_ORIGINAL.store(site.original, Ordering::Release);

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
}
