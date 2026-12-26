use std::{
    ffi::c_void,
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{
        OnceLock,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use iced_x86::{Instruction, Mnemonic, OpKind, Register};
use tracing::warn;
use vibecord_control::{Client, Request, Response};

use super::{
    asm::{InlinePush, decode_at, decode_up_to, inline_push, offset_from, push_inline, read_word},
    plugin_switches,
    settings_icon::{icon_index, icon_names},
    settings_page::settings_pages,
    settings_view::{self, MessageDefault, message_hash, static_default},
    svg_assets,
    theme_colours::{self, ThemeFields},
};
use crate::{
    hook::{HookError, InlineHook},
    image::{Located, MainImage},
    parts::Part,
    registry::Hook,
    scan::Pattern,
};

const COMPOSER_REACH: usize = 0x8000;
const CHILDREN_REACH: usize = 0x2000;
const CHILDREN_CALL_REACH: usize = 6;
const ELEMENT_BYTES: usize = 32;
const ATTACH_KEY: &[u8] = b"CHAT_ATTACH_PLUS_BUTTON_A11Y_LABEL";
const STICKER_KEY: &[u8] = b"STICKER_BUTTON_LABEL";
const RUN_DECODE: usize = 0x800;
const STICKER_DECODE: usize = 0x200;
const CHILD_DECODE: usize = 0x80;
const SETTER_DECODE: usize = 0x100;
const COPY_DECODE: usize = 0x40;
const KEY_TO_SCALE_CALL: usize = 2;
const LOCATION_TO_SVG_CALL: usize = 3;
const LOCATION_TO_CALL: usize = 4;
const LENGTH_BYTES: usize = 8;
const INSET_BYTES: usize = 4 * LENGTH_BYTES;
const INSET_TOP_TO_LEFT: usize = 3 * LENGTH_BYTES;
const LENGTH_DECODE: usize = 0x30;
const EVENING_SHIFT_PIXELS: f32 = -1.5;
const CLICK_STORE: &str = "4c 89 bb ? ? ? ? 48 8d 05 ? ? ? ? 48 89 83";
const CLICK_SLOT_AT: usize = 3;
const BUTTON_NEW_CALL: usize = 1;
const VARIANT_CALL: usize = 2;
const CENTRING_CALLS: usize = 3;
const SILENT_TYPING: &str = "silent-typing";
const BUTTON_ID: &str = "vibecord-silent-typing";
const LABEL_KEY: &str = "VIBECORD_SILENT_TYPING_BUTTON";
const LABEL_TEXT: &str = "Silent Typing";
const ICON: &str = "Keyboard";
const BACK_ICON: &str = "ArrowLargeLeft";
const BACK_ID: &str = "vibecord-back-to-plugins";
const BACK_LABEL_KEY: &str = "VIBECORD_BACK_TO_PLUGINS";
const BACK_LABEL_TEXT: &str = "Back to all plugins";
const BACK_BUTTON_PIXELS: f32 = 24.0;
const BACK_ICON_PIXELS: f32 = 20.0;
const ICON_COLOUR: u32 = 0xb5ba_c1ff;
const SILENT_COLOUR: u32 = 0xf23f_43ff;
const CONTROL_TIMEOUT: Duration = Duration::from_millis(250);
const SHARED_FOREVER: usize = 1 << 40;
const SCRATCH_BYTES: usize = 0x1000;
const LABEL_WORDS: usize = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScaleCall {
    pub function: usize,
    pub key: Option<usize>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ButtonKit {
    pub new: usize,
    pub variant: usize,
    pub variant_value: u32,
    pub size: usize,
    pub inset_left: Option<usize>,
    pub centring: [usize; CENTRING_CALLS],
    pub scale: usize,
    pub scale_call: ScaleCall,
    pub button_size: f32,
    pub svg: usize,
    pub svg_location: usize,
    pub icon_path: usize,
    pub path: usize,
    pub svg_size: usize,
    pub icon_size: f32,
    pub colour: usize,
    pub child: usize,
    pub push_child: Option<usize>,
    pub click_slot: usize,
    pub into_any: usize,
    pub into_any_location: usize,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ComposerButton {
    pub children: usize,
    pub children_original: usize,
    pub push: InlinePush,
    pub kit: ButtonKit,
    pub icon: u16,
    pub back_icon: Option<u16>,
    pub theme: Option<ThemeFields>,
}

struct IconButton {
    id: &'static str,
    label_key: &'static str,
    label_text: &'static str,
    selected: bool,
    size: f32,
    shift: f32,
    icon_size: f32,
    icon: IconPath,
    colour: u32,
    vtable: &'static ClickVtable,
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

#[repr(C)]
pub struct ClickVtable {
    drop: extern "C" fn(*mut usize),
    size: usize,
    align: usize,
    call_once: Click,
    call_mut: Click,
    call: Click,
}

impl ClickVtable {
    pub const fn new(call: Click) -> Self {
        Self {
            drop: keep,
            size: size_of::<usize>(),
            align: align_of::<usize>(),
            call_once: call,
            call_mut: call,
            call,
        }
    }
}

pub struct ElementButton {
    pub id: &'static str,
    pub label_key: &'static str,
    pub label_text: &'static str,
    pub size: f32,
    pub data: *const usize,
    pub vtable: &'static ClickVtable,
}

#[repr(C)]
struct IconPath {
    ptr: *const u8,
    len: usize,
}

pub type Click = extern "C-unwind" fn(*const usize, *const c_void, *mut c_void, *mut c_void);
type ChildrenFn = extern "C-unwind" fn(*mut u8, *mut u8, *mut u8) -> *mut u8;
type PushFn = extern "C-unwind" fn(*mut u8, *mut u8);
type NewFn = extern "C-unwind" fn(*mut u8, *const u8, usize, *mut u8) -> *mut u8;
type VariantFn = extern "C-unwind" fn(*mut u8, *mut u8, u32, u32) -> *mut u8;
type SizeFn = extern "C-unwind" fn(*mut u8, *mut u8, f32) -> *mut u8;
type StyleFn = extern "C-unwind" fn(*mut u8, *mut u8) -> *mut u8;
type ScaleFn = extern "C-unwind" fn() -> f32;
type KeyedScaleFn = extern "C-unwind" fn(*const c_void) -> f32;
type MakeFn = extern "C-unwind" fn(*mut u8, *const c_void) -> *mut u8;
type IconPathFn = extern "C-unwind" fn(u32) -> IconPath;
type PathFn = extern "C-unwind" fn(*mut u8, *mut u8, *const u8, usize) -> *mut u8;
type ColourFn = extern "C-unwind" fn(*mut u8, *mut u8, u32) -> *mut u8;
type CombineFn = extern "C-unwind" fn(*mut u8, *mut u8, *mut u8) -> *mut u8;
type IntoAnyFn = extern "C-unwind" fn(*mut u8, *mut u8, *const c_void) -> *mut u8;
type Translate =
    extern "C-unwind" fn(*mut u8, *const u8, usize, u64, *const MessageDefault) -> *mut u8;

extern "C" fn keep(_: *mut usize) {}

static CLICK_VTABLE: ClickVtable = ClickVtable::new(clicked);
static BACK_VTABLE: ClickVtable = ClickVtable::new(back_clicked);
static BUTTON: OnceLock<ComposerButton> = OnceLock::new();
static SCALE: OnceLock<ScaleCall> = OnceLock::new();
static CHILDREN_ORIGINAL: AtomicUsize = AtomicUsize::new(0);
static HANDLER: OnceLock<usize> = OnceLock::new();

fn function<T: Copy>(address: usize) -> T {
    unsafe { std::mem::transmute_copy::<usize, T>(&address) }
}

extern "C-unwind" fn current_scale() -> f32 {
    SCALE.get().map_or(1.0, |call| {
        let key = call
            .key
            .map_or(std::ptr::null(), |key| key as *const c_void);

        function::<KeyedScaleFn>(call.function)(key)
    })
}

fn read_f32(image: &MainImage, address: usize) -> Option<f32> {
    let bytes = image.readable(address, 4)?;

    Some(f32::from_le_bytes(bytes.try_into().ok()?))
}

fn read_i32(code: &[u8], at: usize) -> Option<i32> {
    Some(i32::from_le_bytes(code.get(at..at + 4)?.try_into().ok()?))
}

fn is_slot_call(instruction: &Instruction) -> bool {
    instruction.mnemonic() == Mnemonic::Call && instruction.is_ip_rel_memory_operand()
}

fn slot_target(image: &MainImage, call: &Instruction) -> Option<usize> {
    is_slot_call(call)
        .then(|| read_word(image, call.ip_rel_memory_address() as usize))
        .flatten()
        .filter(|target| image.is_code(*target))
}

fn agreed<T: PartialEq + Copy>(
    image: &MainImage,
    key: &[u8],
    read: impl Fn(usize) -> Option<T>,
) -> Option<T> {
    let found: Vec<T> = image
        .lea_references(&image.find_data(key))
        .into_iter()
        .filter_map(read)
        .collect();
    let (&first, rest) = found.split_first()?;

    rest.iter().all(|other| *other == first).then_some(first)
}

fn click_slot(image: &MainImage, setter: usize) -> Option<usize> {
    let store = CLICK_STORE.parse::<Pattern>().ok()?;
    let code = image.code(setter, SETTER_DECODE)?;

    let [offset, ..] = store.find_all(code)[..] else {
        return None;
    };

    usize::try_from(read_i32(code, offset + CLICK_SLOT_AT)?).ok()
}

fn mulss_constant(image: &MainImage, instruction: &Instruction) -> Option<f32> {
    (instruction.mnemonic() == Mnemonic::Mulss && instruction.is_ip_rel_memory_operand())
        .then(|| read_f32(image, instruction.ip_rel_memory_address() as usize))
        .flatten()
}

fn length_fields(setter: &[Instruction]) -> Vec<usize> {
    setter
        .iter()
        .take_while(|instruction| instruction.mnemonic() != Mnemonic::Ret)
        .filter(|instruction| {
            instruction.mnemonic() == Mnemonic::Mov
                && instruction.op0_kind() == OpKind::Memory
                && instruction.memory_base() == Register::RSI
                && instruction.op1_kind() == OpKind::Register
                && instruction.op1_register() == Register::RAX
        })
        .map(|store| store.memory_displacement64() as usize)
        .collect()
}

fn left_of_inset(top_setter: &[Instruction], size_setter: &[Instruction]) -> Option<usize> {
    let [top] = length_fields(top_setter)[..] else {
        return None;
    };
    let [width, height] = length_fields(size_setter)[..] else {
        return None;
    };

    (width == top + INSET_BYTES && height == width + LENGTH_BYTES)
        .then_some(top + INSET_TOP_TO_LEFT)
}

fn inset_left(image: &MainImage, top_setter: usize, size_setter: usize) -> Option<usize> {
    left_of_inset(
        &decode_at(image, top_setter, LENGTH_DECODE),
        &decode_at(image, size_setter, LENGTH_DECODE),
    )
}

fn pixels(value: f32) -> u64 {
    u64::from(value.to_bits()) << 32
}

pub fn attach_run(image: &MainImage, site: usize) -> Option<ButtonKit> {
    let run = decode_at(image, site, RUN_DECODE);
    let slot_calls: Vec<usize> = (0..run.len())
        .filter(|&index| is_slot_call(&run[index]))
        .collect();

    let target = |index: usize| slot_target(image, &run[index]);
    let next_slot_call = |after: usize| slot_calls.iter().copied().find(|&index| index > after);

    let new = target(*slot_calls.get(BUTTON_NEW_CALL)?)?;
    let variant_at = *slot_calls.get(VARIANT_CALL)?;
    let variant = target(variant_at)?;
    let variant_value = immediate_in_edx(&run[*slot_calls.get(BUTTON_NEW_CALL)? + 1..variant_at])?;

    let mulss: Vec<usize> = (0..run.len())
        .filter(|&index| mulss_constant(image, &run[index]).is_some())
        .collect();
    let (&first_mulss, &second_mulss) = (mulss.first()?, mulss.get(1)?);

    let scale_call = scale_call(image, &run[..first_mulss])?;

    let size_at = next_slot_call(first_mulss)?;
    let size = target(size_at)?;

    let mut centring = [0; CENTRING_CALLS];
    let mut previous = size_at;

    for setter in &mut centring {
        previous = next_slot_call(previous)?;
        *setter = target(previous)?;
    }

    let icon_id_at = (first_mulss + 1..run.len()).find(|&index| {
        let instruction = &run[index];

        instruction.mnemonic() == Mnemonic::Mov
            && instruction.op0_register() == Register::EDI
            && instruction.op1_kind() == OpKind::Immediate32
            && svg_location(&run[..index]).is_some()
    })?;
    let svg_at = icon_id_at - 1;
    let location = svg_location(&run[..icon_id_at])?;
    let icon_path_at = next_slot_call(icon_id_at)?;
    let path_at = next_slot_call(icon_path_at)?;
    let svg_size_at = next_slot_call(second_mulss)?;
    let colour_at = next_slot_call(svg_size_at)?;
    let hover_at = next_slot_call(colour_at)?;
    let child_at = next_slot_call(hover_at)?;

    let click_slot = slot_calls
        .iter()
        .filter(|&&index| index > child_at)
        .filter_map(|&index| click_slot(image, target(index)?))
        .next()?;

    Some(ButtonKit {
        new,
        variant,
        variant_value,
        size,
        inset_left: slot_calls
            .iter()
            .filter(|&&index| index > variant_at && index < first_mulss)
            .find_map(|&index| inset_left(image, target(index)?, size)),
        centring,
        scale: current_scale as *const () as usize,
        scale_call,
        button_size: mulss_constant(image, &run[first_mulss])?,
        svg: target(svg_at)?,
        svg_location: location,
        icon_path: target(icon_path_at)?,
        path: target(path_at)?,
        svg_size: target(svg_size_at)?,
        icon_size: mulss_constant(image, &run[second_mulss])?,
        colour: target(colour_at)?,
        child: target(child_at)?,
        push_child: pushed_by(image, target(child_at)?),
        click_slot,
        into_any: 0,
        into_any_location: 0,
    })
}

fn immediate_in_edx(arguments: &[Instruction]) -> Option<u32> {
    let set_at = arguments.iter().rposition(|instruction| {
        matches!(
            instruction.op0_register(),
            Register::EDX | Register::RDX | Register::DL
        )
    })?;
    let set = &arguments[set_at];

    match set.mnemonic() {
        Mnemonic::Xor
            if set.op1_kind() == OpKind::Register && set.op1_register() == set.op0_register() =>
        {
            Some(0)
        }

        Mnemonic::Mov if set.op1_kind() == OpKind::Immediate32 => Some(set.immediate32()),
        Mnemonic::Mov if set.op1_kind() == OpKind::Immediate8 => Some(u32::from(set.immediate8())),

        Mnemonic::Pop => {
            let push = arguments.get(set_at.checked_sub(1)?)?;

            (push.mnemonic() == Mnemonic::Push)
                .then(|| u32::try_from(push.immediate64()).ok())
                .flatten()
        }

        _ => None,
    }
}

fn scale_call(image: &MainImage, before_mulss: &[Instruction]) -> Option<ScaleCall> {
    let call = before_mulss.last()?;

    if call.mnemonic() != Mnemonic::Call {
        return None;
    }

    if call.op0_kind() == OpKind::NearBranch64 {
        return Some(ScaleCall {
            function: call.near_branch64() as usize,
            key: None,
        });
    }

    let function = slot_target(image, call)?;
    let arguments = &before_mulss
        [before_mulss.len().saturating_sub(KEY_TO_SCALE_CALL + 1)..before_mulss.len() - 1];

    let key = arguments.iter().rev().find_map(|instruction| {
        (instruction.mnemonic() == Mnemonic::Lea
            && instruction.op0_register() == Register::RDI
            && instruction.is_ip_rel_memory_operand())
        .then(|| instruction.ip_rel_memory_address() as usize)
    })?;

    Some(ScaleCall {
        function,
        key: Some(key),
    })
}

fn svg_location(before_icon: &[Instruction]) -> Option<usize> {
    let (svg, arguments) = before_icon.split_last()?;

    if !is_slot_call(svg) {
        return None;
    }

    arguments
        .iter()
        .rev()
        .take(LOCATION_TO_SVG_CALL)
        .find(|instruction| {
            instruction.mnemonic() == Mnemonic::Lea
                && instruction.op0_register() == Register::RSI
                && instruction.is_ip_rel_memory_operand()
        })
        .map(|lea| lea.ip_rel_memory_address() as usize)
}

fn copy_size(image: &MainImage, function: usize) -> Option<u32> {
    decode_at(image, function, COPY_DECODE)
        .iter()
        .find(|instruction| {
            instruction.mnemonic() == Mnemonic::Mov
                && instruction.op0_register() == Register::EDX
                && instruction.op1_kind() == OpKind::Immediate32
        })
        .map(Instruction::immediate32)
}

fn pushed_by(image: &MainImage, child: usize) -> Option<usize> {
    let calls: Vec<usize> = decode_at(image, child, CHILD_DECODE)
        .iter()
        .take_while(|instruction| instruction.mnemonic() != Mnemonic::Ret)
        .filter(|instruction| is_slot_call(instruction))
        .filter_map(|instruction| slot_target(image, instruction))
        .collect();

    match calls.as_slice() {
        [_convert, push] => Some(*push),
        _ => None,
    }
}

fn sticker_into_any(image: &MainImage, site: usize, button_bytes: u32) -> Option<(usize, usize)> {
    let run = decode_at(image, site, STICKER_DECODE);

    run.iter().enumerate().find_map(|(index, lea)| {
        let is_location = lea.mnemonic() == Mnemonic::Lea
            && lea.op0_register() == Register::RDX
            && lea.is_ip_rel_memory_operand();

        if !is_location {
            return None;
        }

        let call = run
            .iter()
            .skip(index + 1)
            .take(LOCATION_TO_CALL)
            .find(|instruction| instruction.mnemonic() == Mnemonic::Call)?;

        let into_any = slot_target(image, call)?;

        (copy_size(image, into_any) == Some(button_bytes))
            .then_some((into_any, lea.ip_rel_memory_address() as usize))
    })
}

fn copies_vec_to_rdx(instructions: &[Instruction], at: usize, vec: usize) -> Option<usize> {
    let load = &instructions[at];
    let store = instructions.get(at + 1)?;

    let copied = load.mnemonic() == Mnemonic::Movups
        && load.op0_kind() == OpKind::Register
        && offset_from(load, Register::RSP) == Some(vec)
        && store.mnemonic() == Mnemonic::Movaps
        && store.memory_base() == Register::RDX
        && store.memory_displacement64() == 0
        && store.op1_kind() == OpKind::Register
        && store.op1_register() == load.op0_register();

    if !copied {
        return None;
    }

    instructions
        .iter()
        .enumerate()
        .skip(at + 2)
        .take(CHILDREN_CALL_REACH)
        .take_while(|(_, instruction)| {
            !matches!(instruction.op0_register(), Register::RDX | Register::EDX)
        })
        .find(|(_, instruction)| instruction.mnemonic() == Mnemonic::Call)
        .filter(|(_, call)| is_slot_call(call))
        .map(|(_, call)| call.ip() as usize)
}

pub fn composer_at(image: &MainImage, site: usize) -> Option<(usize, InlinePush)> {
    let before = decode_up_to(image, site, COMPOSER_REACH)?;
    let after = decode_at(image, site, CHILDREN_REACH);

    let pushes: Vec<InlinePush> = (0..before.len())
        .filter_map(|at| inline_push(image, &before, at))
        .filter(|push| push.base == Register::RSP && push.stride == ELEMENT_BYTES)
        .collect();

    let calls: Vec<(usize, InlinePush)> = (0..after.len())
        .filter_map(|at| {
            pushes
                .iter()
                .find_map(|push| copies_vec_to_rdx(&after, at, push.vec).map(|call| (call, *push)))
        })
        .collect();

    let [(children, push)] = calls[..] else {
        return None;
    };

    pushes
        .iter()
        .filter(|other| other.vec == push.vec)
        .all(|other| *other == push)
        .then_some((children, push))
}

pub fn resolve(image: &MainImage) -> Option<ComposerButton> {
    let (children, push) =
        agreed(image, ATTACH_KEY, |site| composer_at(image, site)).part("children, push")?;
    let children_call = decode_at(image, children, 6)
        .into_iter()
        .next()
        .part("children call")?;
    let children_original = slot_target(image, &children_call).part("children original")?;

    let mut kit = agreed(image, ATTACH_KEY, |site| attach_run(image, site)).part("kit")?;

    let button_bytes = copy_size(image, kit.size).part("button bytes")?;
    let (into_any, into_any_location) = agreed(image, STICKER_KEY, |site| {
        sticker_into_any(image, site, button_bytes)
    })
    .part("into any, into any location")?;

    kit.into_any = into_any;
    kit.into_any_location = into_any_location;

    let names = icon_names(image).part("names")?;
    let icon = icon_index(names, ICON).part("icon")?;

    Some(ComposerButton {
        children,
        children_original,
        push,
        kit,
        icon,
        back_icon: icon_index(names, BACK_ICON),
        theme: theme_colours::resolve(image, children),
    })
}

fn handler() -> *const usize {
    *HANDLER.get_or_init(|| {
        let shared: &'static mut [usize; 3] =
            Box::leak(Box::new([SHARED_FOREVER, SHARED_FOREVER, 0]));

        shared.as_ptr() as usize
    }) as *const usize
}

fn flip_silent_typing(window: *mut c_void) {
    let enabled = !plugin_switches::is_on(SILENT_TYPING);

    let answer = Client::from_env(CONTROL_TIMEOUT).and_then(|mut client| {
        client.send(&Request::SetEnabled {
            plugin: SILENT_TYPING.to_owned(),
            enabled,
        })
    });

    match answer {
        Ok(Response::Changed { plugin, .. }) => plugin_switches::learn_one(&plugin),
        Ok(other) => warn!(
            answer = other.name(),
            "the control socket refused Silent Typing's switch"
        ),
        Err(error) => warn!(%error, "switching Silent Typing from the composer failed"),
    }

    settings_view::refresh_window(window);
}

extern "C-unwind" fn clicked(
    _data: *const usize,
    _event: *const c_void,
    window: *mut c_void,
    _app: *mut c_void,
) {
    let _ = catch_unwind(AssertUnwindSafe(|| flip_silent_typing(window)));
}

extern "C-unwind" fn back_clicked(
    _data: *const usize,
    _event: *const c_void,
    window: *mut c_void,
    _app: *mut c_void,
) {
    let _ = catch_unwind(AssertUnwindSafe(|| settings_view::close_plugin(window)));
}

pub fn button_kit() -> Option<ButtonKit> {
    BUTTON.get().map(|button| button.kit)
}

pub fn back_button_available() -> bool {
    BUTTON
        .get()
        .is_some_and(|button| button.back_icon.is_some())
}

pub fn back_button(out: *mut u8) -> bool {
    let Some(button) = BUTTON.get() else {
        return false;
    };
    let Some(icon) = button.back_icon else {
        return false;
    };

    let spec = IconButton {
        id: BACK_ID,
        label_key: BACK_LABEL_KEY,
        label_text: BACK_LABEL_TEXT,
        selected: false,
        size: BACK_BUTTON_PIXELS,
        shift: 0.0,
        icon_size: BACK_ICON_PIXELS,
        icon: function::<IconPathFn>(button.kit.icon_path)(u32::from(icon)),
        colour: ICON_COLOUR,
        vtable: &BACK_VTABLE,
    };

    build_icon_button(button.kit, out, &spec)
}

fn build(button: &ComposerButton, out: *mut u8, frame: *const u8) -> bool {
    let silent = plugin_switches::is_on(SILENT_TYPING);

    let icon = if silent && svg_assets::serving() {
        IconPath {
            ptr: svg_assets::KEYBOARD_SLASH.as_ptr(),
            len: svg_assets::KEYBOARD_SLASH.len(),
        }
    } else {
        function::<IconPathFn>(button.kit.icon_path)(u32::from(button.icon))
    };

    let spec = IconButton {
        id: BUTTON_ID,
        label_key: LABEL_KEY,
        label_text: LABEL_TEXT,
        selected: silent,
        size: button.kit.button_size,
        shift: EVENING_SHIFT_PIXELS,
        icon_size: button.kit.icon_size,
        icon,
        colour: icon_colour(button, frame, silent),
        vtable: &CLICK_VTABLE,
    };

    build_icon_button(button.kit, out, &spec)
}

fn build_icon_button(kit: ButtonKit, out: *mut u8, spec: &IconButton) -> bool {
    let Some(view) = settings_view::kit() else {
        return false;
    };

    let mut label = [0_usize; LABEL_WORDS];
    let mut first = Scratch::new();
    let mut second = Scratch::new();
    let mut svg = Scratch::new();
    let mut spare = Scratch::new();

    function::<Translate>(view.translate)(
        label.as_mut_ptr().cast(),
        spec.label_key.as_ptr(),
        spec.label_key.len(),
        message_hash(spec.label_key),
        &static_default(spec.label_text),
    );

    let scale = function::<ScaleFn>(kit.scale)();

    function::<NewFn>(kit.new)(
        first.at(),
        spec.id.as_ptr(),
        spec.id.len(),
        label.as_mut_ptr().cast(),
    );
    function::<VariantFn>(kit.variant)(
        second.at(),
        first.at(),
        kit.variant_value,
        u32::from(spec.selected),
    );
    function::<SizeFn>(kit.size)(first.at(), second.at(), scale * spec.size);

    if let Some(left) = kit.inset_left.filter(|_| spec.shift != 0.0) {
        unsafe {
            first
                .at()
                .add(left)
                .cast::<u64>()
                .write_unaligned(pixels(scale * spec.shift));
        }
    }

    for setter in kit.centring {
        function::<StyleFn>(setter)(second.at(), first.at());
        std::mem::swap(&mut first, &mut second);
    }

    function::<MakeFn>(kit.svg)(svg.at(), kit.svg_location as *const c_void);
    function::<PathFn>(kit.path)(spare.at(), svg.at(), spec.icon.ptr, spec.icon.len);
    function::<SizeFn>(kit.svg_size)(svg.at(), spare.at(), scale * spec.icon_size);
    function::<ColourFn>(kit.colour)(spare.at(), svg.at(), spec.colour);
    function::<CombineFn>(kit.child)(second.at(), first.at(), spare.at());

    unsafe {
        second
            .at()
            .add(kit.click_slot)
            .cast::<usize>()
            .write_unaligned(handler() as usize);
        second
            .at()
            .add(kit.click_slot + size_of::<usize>())
            .cast::<usize>()
            .write_unaligned(spec.vtable as *const ClickVtable as usize);
    }

    function::<IntoAnyFn>(kit.into_any)(out, second.at(), kit.into_any_location as *const c_void);

    true
}

pub fn element_button(out: *mut u8, child: *mut u8, spec: &ElementButton) -> bool {
    let Some(kit) = button_kit() else {
        return false;
    };
    let Some(push) = kit.push_child else {
        return false;
    };
    let Some(view) = settings_view::kit() else {
        return false;
    };

    let mut label = [0_usize; LABEL_WORDS];
    let mut first = Scratch::new();
    let mut second = Scratch::new();

    function::<Translate>(view.translate)(
        label.as_mut_ptr().cast(),
        spec.label_key.as_ptr(),
        spec.label_key.len(),
        message_hash(spec.label_key),
        &static_default(spec.label_text),
    );

    let scale = function::<ScaleFn>(kit.scale)();

    function::<NewFn>(kit.new)(
        first.at(),
        spec.id.as_ptr(),
        spec.id.len(),
        label.as_mut_ptr().cast(),
    );
    function::<VariantFn>(kit.variant)(second.at(), first.at(), kit.variant_value, 0);
    function::<SizeFn>(kit.size)(first.at(), second.at(), scale * spec.size);

    for setter in kit.centring {
        function::<StyleFn>(setter)(second.at(), first.at());
        std::mem::swap(&mut first, &mut second);
    }

    function::<PushFn>(push)(first.at(), child);

    unsafe {
        first
            .at()
            .add(kit.click_slot)
            .cast::<usize>()
            .write_unaligned(spec.data as usize);
        first
            .at()
            .add(kit.click_slot + size_of::<usize>())
            .cast::<usize>()
            .write_unaligned(spec.vtable as *const ClickVtable as usize);
    }

    function::<IntoAnyFn>(kit.into_any)(out, first.at(), kit.into_any_location as *const c_void);

    true
}

fn icon_colour(button: &ComposerButton, frame: *const u8, silent: bool) -> u32 {
    let fixed = if silent { SILENT_COLOUR } else { ICON_COLOUR };

    button
        .theme
        .and_then(|theme| {
            let field = if silent { theme.danger } else { theme.icon };

            theme_colours::colour(frame, theme, field)
        })
        .unwrap_or(fixed)
}

#[unsafe(naked)]
extern "C" fn children_entry() {
    std::arch::naked_asm!(
        "lea rcx, [rsp + 8]",
        "jmp {detour}",
        detour = sym children_detour,
    )
}

extern "C-unwind" fn children_detour(
    out: *mut u8,
    div: *mut u8,
    buttons: *mut u8,
    frame: *const u8,
) -> *mut u8 {
    let original = function::<ChildrenFn>(CHILDREN_ORIGINAL.load(Ordering::Acquire));

    if let Some(button) = BUTTON.get() {
        let mut element = Scratch::new();

        let built = catch_unwind(AssertUnwindSafe(|| build(button, element.at(), frame)));

        if built.unwrap_or(false) {
            unsafe { push_inline(&button.push, buttons, element.at()) };
        }
    }

    original(out, div, buttons)
}

pub struct SilentTypingButton;

impl Hook for SilentTypingButton {
    fn id(&self) -> &'static str {
        "silent-typing-button"
    }

    fn summary(&self) -> &'static str {
        "puts a Silent Typing switch among the message box's buttons (Silent Typing)"
    }

    fn locate(&self, image: &MainImage) -> Located {
        let view = settings_pages(image).and_then(|pages| pages.view);

        if let Some(view) = view {
            settings_view::install_kit(view);
        }

        match resolve(image).filter(|_| view.is_some()) {
            Some(button) => {
                let _ = SCALE.set(button.kit.scale_call);
                let _ = BUTTON.set(button);

                Located::At(button.children)
            }

            None => Located::NotFound,
        }
    }

    unsafe fn install(&self, target: *mut u8) -> Result<InlineHook, HookError> {
        let Some(button) = BUTTON.get() else {
            return Err(HookError::Unresolved { ip: target as u64 });
        };

        CHILDREN_ORIGINAL.store(button.children_original, Ordering::Release);

        let installed = unsafe { InlineHook::redirect_call(target, children_entry as *const u8) }?;

        plugin_switches::refresh_in_background();

        Ok(installed)
    }
}

#[cfg(test)]
mod tests {
    use super::{super::asm::decode, *};

    #[test]
    fn the_click_store_parses() {
        assert!(CLICK_STORE.parse::<Pattern>().is_ok());
    }

    #[test]
    fn the_left_inset_is_read_only_where_the_size_follows_the_inset() {
        let top = decode(
            &[
                0x66, 0x0f, 0x7e, 0xc0, 0x48, 0xc1, 0xe0, 0x20, 0x48, 0x89, 0x86, 0xc8, 0x01, 0x00,
                0x00, 0xc3,
            ],
            0x1000,
        );
        let size = |width: u8| {
            decode(
                &[
                    0x48,
                    0x89,
                    0x86,
                    width,
                    0x01,
                    0x00,
                    0x00,
                    0x48,
                    0x89,
                    0x86,
                    width + 8,
                    0x01,
                    0x00,
                    0x00,
                    0xc3,
                ],
                0x2000,
            )
        };

        assert_eq!(left_of_inset(&top, &size(0xe8)), Some(0x1e0));
        assert_eq!(left_of_inset(&top, &size(0xd8)), None);
        assert_eq!(left_of_inset(&size(0xe8), &size(0xe8)), None);
    }

    #[test]
    fn reads_the_variant_from_its_argument() {
        let cleared = decode(&[0x31, 0xd2, 0x0f, 0xb6, 0x4c, 0x24, 0x97], 0x1000);
        let moved = decode(&[0xba, 0x04, 0x00, 0x00, 0x00], 0x1000);
        let pushed = decode(&[0x6a, 0x04, 0x5a], 0x1000);
        let unknown = decode(&[0x8b, 0x54, 0x24, 0x10], 0x1000);

        assert_eq!(immediate_in_edx(&cleared), Some(0));
        assert_eq!(immediate_in_edx(&moved), Some(4));
        assert_eq!(immediate_in_edx(&pushed), Some(4));
        assert_eq!(immediate_in_edx(&unknown), None);
    }

    #[test]
    fn the_handler_is_shared_forever() {
        let shared = handler();

        assert_eq!(unsafe { *shared }, SHARED_FOREVER);
        assert_eq!(handler(), shared);
    }
}
