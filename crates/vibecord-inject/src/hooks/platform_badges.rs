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
    platform_icons::{
        PLATFORM_ICONS, crown_call, decode, function, gpr, id_slot, is_stack_read, read_usize,
        stored_by, synced_before,
    },
    platforms::{
        PLATFORM_COUNT, Place, platforms_of, refresh_in_background, shows, status_colour, statuses,
    },
    settings_icon::{icon_index, icon_names},
    settings_view::{self, ViewKit},
    silent_typing_button::{ButtonKit, button_kit},
    text_field::slot_call,
};
use crate::{
    hook::{HookError, InlineHook},
    image::{Located, MainImage},
    registry::Hook,
    scan::Pattern,
};

const ANCHORS: [Anchor; CHILD_SITES] = [
    Anchor {
        text: b"dm-name-box",
        key: KeyAt::Avatar {
            shared_with: b"friend-row-name",
        },
        parent: Parent::Div,
        place: Place::DmList,
    },
    Anchor {
        text: b"friend-row-name",
        key: KeyAt::Before,
        parent: Parent::Other,
        place: Place::FriendsPage,
    },
];
const CHILD_SITES: usize = 2;
const PROFILE_OPEN_NAME: &[u8] = b"profile-open-name";
const CARD_NAME_ID: &[u8] = b"fsb-name";
const CARD_PROLOGUE: &str = "55 41 57 41 56 41 55 41 54 53 48 81 ec";
const CARD_PROLOGUE_SEARCH: usize = 0x200;
const CARD_AFTER_ID: usize = 0x20;
const ID_STORE_REACH: usize = 4;
const ANCHOR_REACH: usize = 0x1000;
const KEY_BEFORE_REACH: usize = 0x40;
const AVATAR_BEFORE: usize = 0x4000;
const SHARED_BEFORE: usize = 0x8000;
const ARGUMENT_SETUP: usize = 8;
const UNCHECKED_SLOT: usize = usize::MAX >> 1;
const WORD: usize = size_of::<usize>();
const CENTRE_SETTER: &str = "41 56 53 50 48 89 f3 49 89 fe 48 89 f7 ff 15 ? ? ? ?";
const CENTRE_SETTER_AT: usize = 1;
const CALLEE_DECODE: usize = 0x60;
const PROFILE_KEY_DECODE: usize = 0x80;
const CALL_BEFORE_REACH: usize = 0x20;
const SYNC_TRIES: usize = 16;
const ID_KEY_AT: usize = 8;
const ICON_PIXELS: f32 = 16.0;
const ICON_GAP_REMS: f32 = 0.25;
const SCRATCH_BYTES: usize = 0x1000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum KeyAt {
    Before,
    Avatar { shared_with: &'static [u8] },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Parent {
    Div,
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Anchor {
    text: &'static [u8],
    key: KeyAt,
    parent: Parent,
    place: Place,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChildSite {
    pub call: usize,
    pub original: usize,
    pub key_slot: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProfileSite {
    pub builder: usize,
    pub id_at: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CardNameSite {
    pub builder: usize,
    pub id_at: usize,
    pub div_bytes: usize,
}

#[derive(Clone, Copy, Debug)]
struct Kit {
    view: ViewKit,
    button: ButtonKit,
    svg_into_any: usize,
    centre: Option<usize>,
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
type ScaleFn = extern "C-unwind" fn() -> f32;
type ProfileFn = extern "C-unwind" fn(*mut u8, *mut u8, usize, usize, usize, usize) -> *mut u8;
type CardNameFn =
    extern "C-unwind" fn(*mut u8, *const u8, usize, usize, usize, usize, usize) -> *mut u8;

static KIT: OnceLock<Option<Kit>> = OnceLock::new();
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
        .and_then(|slot| read_usize(image, slot))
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

pub fn avatar_key(leading: &[Instruction], is_shared: impl Fn(usize) -> bool) -> Option<usize> {
    let mut loads = leading.iter().enumerate().filter_map(|(at, instruction)| {
        let slot = slot_call(instruction).filter(|slot| is_shared(*slot))?;
        let setup = &leading[at.saturating_sub(ARGUMENT_SETUP)..at];

        if !setup.iter().any(is_xor_edx) {
            return None;
        }

        let load = setup.iter().rposition(|instruction| {
            is_stack_read(instruction) && instruction.op0_register() == Register::RSI
        })?;

        Some((slot, at.saturating_sub(ARGUMENT_SETUP) + load))
    });

    let (_, load) = loads.next()?;

    if loads.next().is_some() {
        return None;
    }

    let rise: i64 = leading[load..].iter().map(rsp_rise).sum();

    usize::try_from(leading[load].memory_displacement64() as i64 - rise).ok()
}

fn slots_near(image: &MainImage, text: &[u8]) -> HashSet<usize> {
    image
        .lea_references(&image.find_data(text))
        .into_iter()
        .filter_map(|lea| synced_before(image, lea, SHARED_BEFORE))
        .flatten()
        .filter_map(|instruction| slot_call(&instruction))
        .collect()
}

fn key_before(image: &MainImage, lea: usize) -> Option<usize> {
    let (from, code) = image.code_before(lea, KEY_BEFORE_REACH)?;

    (0..SYNC_TRIES).find_map(|skip| id_slot(&decode(code.get(skip..)?, from + skip), lea))
}

fn child_site(
    image: &MainImage,
    anchor: &Anchor,
    view: &ViewKit,
    convert: usize,
) -> Option<ChildSite> {
    let target_of = |slot: usize| read_usize(image, slot).filter(|target| image.is_code(*target));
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

            let key_slot = match anchor.key {
                KeyAt::Before => key_before(image, lea)?,
                KeyAt::Avatar { .. } => UNCHECKED_SLOT,
            };

            let call = crown_call(after, key_slot, |slot| {
                target_of(slot).is_some_and(is_child)
            })?;
            let at = after
                .iter()
                .position(|instruction| instruction.ip() as usize == call)?;
            let original = target_of(slot_call(&after[at])?)?;

            let key_slot = match anchor.key {
                KeyAt::Before => key_slot,
                KeyAt::Avatar { shared_with } => {
                    let shared = slots_near(image, shared_with);
                    let mut leading = synced_before(image, lea, AVATAR_BEFORE)?;

                    leading.extend_from_slice(&after[..at]);

                    let key_slot = avatar_key(&leading, |slot| shared.contains(&slot))?;

                    let still = crown_call(after, key_slot, |slot| {
                        target_of(slot).is_some_and(is_child)
                    });

                    (still == Some(call)).then_some(key_slot)?
                }
            };

            Some(ChildSite {
                call,
                original,
                key_slot,
            })
        });

    let site = found.next()?;

    found.next().is_none().then_some(site)
}

pub fn profile_id_at(instructions: &[Instruction]) -> Option<usize> {
    let first_call = instructions.iter().position(|instruction| {
        instruction.mnemonic() == Mnemonic::Call && instruction.op0_kind() == OpKind::NearBranch64
    })?;

    instructions[..first_call]
        .iter()
        .rev()
        .find_map(|instruction| {
            (instruction.mnemonic() == Mnemonic::Add
                && instruction.op0_kind() == OpKind::Register
                && instruction.op0_register() == Register::RSI
                && matches!(
                    instruction.op1_kind(),
                    OpKind::Immediate32to64 | OpKind::Immediate8to64
                ))
            .then(|| instruction.immediate(1) as usize)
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

fn register_copy_of(instruction: &Instruction, source: Register) -> Option<Register> {
    (instruction.mnemonic() == Mnemonic::Mov
        && instruction.op0_kind() == OpKind::Register
        && instruction.op0_register().is_gpr64()
        && instruction.op1_kind() == OpKind::Register
        && instruction.op1_register() == source)
        .then(|| instruction.op0_register())
}

fn field_load(instruction: &Instruction, base: Register) -> Option<(Register, usize)> {
    (instruction.mnemonic() == Mnemonic::Mov
        && instruction.op0_kind() == OpKind::Register
        && instruction.op0_register().is_gpr64()
        && instruction.op1_kind() == OpKind::Memory
        && instruction.memory_base() == base
        && instruction.memory_index() == Register::None)
        .then(|| {
            usize::try_from(instruction.memory_displacement64())
                .ok()
                .map(|offset| (instruction.op0_register(), offset))
        })
        .flatten()
}

fn stores_register(instruction: &Instruction, value: Register) -> bool {
    instruction.mnemonic() == Mnemonic::Mov
        && instruction.op0_kind() == OpKind::Memory
        && instruction.op1_kind() == OpKind::Register
        && instruction.op1_register() == value
}

fn stores_length(instruction: &Instruction, len: usize) -> bool {
    instruction.mnemonic() == Mnemonic::Mov
        && instruction.op0_kind() == OpKind::Memory
        && matches!(
            instruction.op1_kind(),
            OpKind::Immediate32to64 | OpKind::Immediate32
        )
        && instruction.immediate(1) == len as u64
}

pub fn card_id_at(instructions: &[Instruction], id_lea: usize, id_len: usize) -> Option<usize> {
    let at = instructions
        .iter()
        .position(|instruction| instruction.ip() as usize == id_lea)?;
    let (before, after) = instructions.split_at(at);
    let after = after.get(1..)?;
    let after = &after[..after.len().min(ID_STORE_REACH)];

    let holder_at = before
        .iter()
        .position(|instruction| register_copy_of(instruction, Register::RSI).is_some())?;
    let holder = register_copy_of(&before[holder_at], Register::RSI)?;

    if before[..holder_at]
        .iter()
        .any(|instruction| writes(instruction, Register::RSI))
    {
        return None;
    }

    let load_at = before
        .iter()
        .rposition(|instruction| field_load(instruction, holder).is_some())?;
    let (value, id_at) = field_load(&before[load_at], holder)?;

    if load_at < holder_at
        || before[holder_at + 1..load_at]
            .iter()
            .any(|instruction| writes(instruction, holder))
    {
        return None;
    }

    if !after
        .iter()
        .any(|instruction| stores_length(instruction, id_len))
    {
        return None;
    }

    let mut carried = before[load_at + 1..].iter().chain(after);

    carried
        .find(|instruction| stores_register(instruction, value) || writes(instruction, value))
        .filter(|instruction| stores_register(instruction, value))
        .map(|_| id_at)
}

fn makes_div(image: &MainImage, instructions: &[Instruction], until: usize, div: usize) -> bool {
    instructions
        .iter()
        .take_while(|instruction| (instruction.ip() as usize) < until)
        .filter_map(slot_call)
        .filter_map(|slot| read_usize(image, slot))
        .any(|target| target == div)
}

fn card_name_site(image: &MainImage, view: &ViewKit) -> Option<CardNameSite> {
    let prologue: Pattern = CARD_PROLOGUE.parse().ok()?;
    let div_bytes = copy_size(&decode(
        image.code(view.picks.child, CALLEE_DECODE)?,
        view.picks.child,
    ))? as usize;

    if div_bytes > SCRATCH_BYTES {
        return None;
    }

    let mut sites: Vec<CardNameSite> = image
        .lea_references(&image.find_data(CARD_NAME_ID))
        .into_iter()
        .filter_map(|lea| {
            let (from, window) = image.code_before(lea, CARD_PROLOGUE_SEARCH)?;

            let builder = from + prologue.find_all(window).last()?;
            let instructions = decode(image.code(builder, lea - builder + CARD_AFTER_ID)?, builder);

            let id_at = card_id_at(&instructions, lea, CARD_NAME_ID.len())?;

            makes_div(image, &instructions, lea, view.picks.div).then_some(CardNameSite {
                builder,
                id_at,
                div_bytes,
            })
        })
        .collect();

    sites.sort_unstable_by_key(|site| site.builder);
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

fn resolve(image: &MainImage) -> Option<Kit> {
    let view = settings_view::kit()?;
    let button = button_kit()?;
    let names = icon_names(image)?;

    let convert = first_slot_target(image, view.picks.child)?;
    let svg_into_any = first_slot_target(image, button.child)?;

    let sites = ANCHORS.map(|anchor| child_site(image, &anchor, &view, convert));

    Some(Kit {
        view,
        button,
        svg_into_any,
        centre: items_centre(image, &button, &view),
        icons: PLATFORM_ICONS.map(|name| icon_index(names, name)),
        sites,
        profile: profile_site(image),
        card_name: card_name_site(image, &view),
    })
}

fn resolved(image: &MainImage) -> Option<Kit> {
    *KIT.get_or_init(|| resolve(image))
}

fn kit() -> Option<&'static Kit> {
    KIT.get()?.as_ref()
}

fn icon_element(kit: &Kit, icon: u16, colour: u32, out: *mut u8) {
    let button = kit.button;

    let mut svg = Scratch::new();
    let mut spare = Scratch::new();

    let scale = function::<ScaleFn>(button.scale)();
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

fn wrap_div(kit: &Kit, site: CardNameSite, div: *mut u8, platforms: u8) {
    let mut name = Scratch::new();

    function::<RestyleFn>(kit.view.into_any)(name.at(), div);

    let mut row = row_with_icons(kit, name.at(), platforms);

    unsafe { std::ptr::copy_nonoverlapping(row.at(), div, site.div_bytes) };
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

fn card_platforms(entry: *const u8) -> u8 {
    let Some(site) = kit().and_then(|kit| kit.card_name) else {
        return 0;
    };

    if !shows(Place::ActiveNow) {
        return 0;
    }

    let user = unsafe { entry.add(site.id_at).cast::<u64>().read_unaligned() };

    platforms_of(user)
}

extern "C-unwind" fn card_name_detour(
    out: *mut u8,
    entry: *const u8,
    kind: usize,
    fourth: usize,
    fifth: usize,
    sixth: usize,
    seventh: usize,
) -> *mut u8 {
    let original = function::<CardNameFn>(CARD_NAME_ORIGINAL.load(Ordering::Acquire));

    let platforms = catch_unwind(AssertUnwindSafe(|| card_platforms(entry))).unwrap_or(0);

    let built = original(out, entry, kind, fourth, fifth, sixth, seventh);

    if platforms != 0
        && let Some(kit) = kit()
        && let Some(site) = kit.card_name
    {
        let _ = catch_unwind(AssertUnwindSafe(|| wrap_div(kit, site, out, platforms)));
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

    fn locate(&self, image: &MainImage) -> Located {
        resolved(image)
            .and_then(|kit| kit.sites[INDEX])
            .map_or(Located::NotFound, |site| Located::At(site.call))
    }

    unsafe fn install(&self, target: *mut u8) -> Result<InlineHook, HookError> {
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

    fn locate(&self, image: &MainImage) -> Located {
        resolved(image)
            .and_then(|kit| kit.profile)
            .map_or(Located::NotFound, |site| Located::At(site.builder))
    }

    unsafe fn install(&self, target: *mut u8) -> Result<InlineHook, HookError> {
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

    fn locate(&self, image: &MainImage) -> Located {
        resolved(image)
            .and_then(|kit| kit.card_name)
            .map_or(Located::NotFound, |site| Located::At(site.builder))
    }

    unsafe fn install(&self, target: *mut u8) -> Result<InlineHook, HookError> {
        if kit().and_then(|kit| kit.card_name).is_none() {
            return Err(HookError::Unresolved { ip: target as u64 });
        }

        let installed = unsafe {
            InlineHook::install_with(target, card_name_detour as *const u8, |trampoline| {
                CARD_NAME_ORIGINAL.store(trampoline as usize, Ordering::Release);
            })
        }?;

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

    const CARD_NAME_BUILDER: &str = "55 41 57 41 56 41 55 41 54 53 48 81 ec 58 07 00 00 4c 89 4c 24 10 4d 89 c6 49 89 cd 89 \
         d3 49 89 f4 48 89 7c 24 18 48 8b ac 24 90 07 00 00 48 89 ef ff 15 9a 8f e7 0b 48 83 c0 \
         10 48 8d bc 24 80 00 00 00 48 89 c6 e8 ba 4c 2e fe 48 8d 35 f7 1b 62 0b 48 8d bc 24 38 \
         01 00 00 ff 15 81 8f e7 0b 48 8d bc 24 48 04 00 00 48 8d b4 24 38 01 00 00 ff 15 73 2d \
         e8 0b 48 8d bc 24 38 01 00 00 48 8d b4 24 48 04 00 00 ff 15 65 2d e8 0b 48 8d bc 24 48 \
         04 00 00 48 8d b4 24 38 01 00 00 ff 15 27 9d e7 0b 48 8d bc 24 b0 00 00 00 48 8d b4 24 \
         48 04 00 00 ff 15 11 27 e8 0b 49 8b 84 24 28 02 00 00 4c 8d bc 24 38 01 00 00 41 c6 47 \
         10 18 48 8d 0d dd 77 e8 f4 49 89 4f 18 49 c7 47 20 08 00 00 00 49 89 47 08";
    const CARD_NAME_AT: usize = 0x0ca7_5647;
    const CARD_NAME_LEA: usize = 0x0ca7_5714;

    #[test]
    fn the_active_now_name_is_keyed_by_the_user_its_id_is_formatted_from() {
        let code = bytes(CARD_NAME_BUILDER);

        let instructions = decode(&code, CARD_NAME_AT);

        assert_eq!(
            card_id_at(&instructions, CARD_NAME_LEA, CARD_NAME_ID.len()),
            Some(0x228)
        );
        assert_eq!(card_id_at(&instructions, CARD_NAME_LEA, 9), None);
        assert_eq!(card_id_at(&instructions, CARD_NAME_LEA + 1, 8), None);
    }

    #[test]
    fn the_active_now_builder_is_found_by_its_prologue_before_the_id() {
        let code = bytes(CARD_NAME_BUILDER);
        let prologue: Pattern = CARD_PROLOGUE.parse().unwrap();

        assert_eq!(
            prologue.find_all(&code[..CARD_NAME_LEA - CARD_NAME_AT]),
            [0]
        );
    }

    #[test]
    fn an_active_now_key_overwritten_before_its_id_is_not_taken() {
        let mut code = bytes(CARD_NAME_BUILDER);
        let lea_at = CARD_NAME_LEA - CARD_NAME_AT;

        code.splice(lea_at..lea_at, bytes("48 31 c0"));

        let instructions = decode(&code, CARD_NAME_AT);

        assert_eq!(
            card_id_at(&instructions, CARD_NAME_LEA + 3, CARD_NAME_ID.len()),
            None
        );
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

        assert_eq!(avatar_key(&leading, |slot| slot == AVATAR_SLOT), Some(0x80));
        assert_eq!(avatar_key(&leading, |_| false), None);
    }
}
