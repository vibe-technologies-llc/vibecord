use std::{
    ffi::c_void,
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{
        OnceLock,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use iced_x86::{Decoder, DecoderOptions, Instruction, Mnemonic, OpKind, Register};
use tracing::warn;
use vibecord_control::{Client, Request, Response};

use super::{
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
    registry::Hook,
    scan::Pattern,
};

const SLOT_LOOP: &str = "49 83 fe 06 0f 84 ? ? ? ? 47 0f b6 2c 3e 48 8b 44 24 ? 48 8b 38 44 89 ee \
     ff d5 80 fa ff 0f 84";
const BUTTONS_INIT: &str = "48 c7 40 08 08 00 00 00 48 83 60 10 00 45 31 f6 4c 8d 3d";
const BUTTONS_LEA_BACK: usize = 12;
const BUTTONS_OFFSET_AT: usize = 4;
const COMPOSER_REACH: usize = 0x8000;
const ATTACH_KEY: &[u8] = b"CHAT_ATTACH_PLUS_BUTTON_A11Y_LABEL";
const STICKER_KEY: &[u8] = b"STICKER_BUTTON_LABEL";
const RUN_DECODE: usize = 0x500;
const STICKER_DECODE: usize = 0x200;
const CHILD_DECODE: usize = 0x80;
const SETTER_DECODE: usize = 0x100;
const LOCATION_TO_CALL: usize = 4;
const CLICK_STORE: &str = "4c 89 bb ? ? ? ? 48 8d 05 ? ? ? ? 48 89 83";
const CLICK_SLOT_AT: usize = 3;
const BUTTON_NEW_CALL: usize = 1;
const VARIANT_CALL: usize = 2;
const CENTRING_CALLS: usize = 3;
const COMPOSER_VARIANT: u32 = 4;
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

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ButtonKit {
    pub new: usize,
    pub variant: usize,
    pub size: usize,
    pub centring: [usize; CENTRING_CALLS],
    pub scale: usize,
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
    pub push: usize,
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
static CHILDREN_ORIGINAL: AtomicUsize = AtomicUsize::new(0);
static HANDLER: OnceLock<usize> = OnceLock::new();

fn function<T: Copy>(address: usize) -> T {
    unsafe { std::mem::transmute_copy::<usize, T>(&address) }
}

fn read_word(image: &MainImage, address: usize) -> Option<usize> {
    let bytes = image.readable(address, size_of::<usize>())?;

    Some(usize::from_le_bytes(bytes.try_into().ok()?))
}

fn read_f32(image: &MainImage, address: usize) -> Option<f32> {
    let bytes = image.readable(address, 4)?;

    Some(f32::from_le_bytes(bytes.try_into().ok()?))
}

fn read_i32(code: &[u8], at: usize) -> Option<i32> {
    Some(i32::from_le_bytes(code.get(at..at + 4)?.try_into().ok()?))
}

fn decode(image: &MainImage, at: usize, bytes: usize) -> Vec<Instruction> {
    let Some(code) = image.code(at, bytes) else {
        return Vec::new();
    };

    Decoder::with_ip(64, code, at as u64, DecoderOptions::NONE)
        .into_iter()
        .take_while(|instruction| !instruction.is_invalid())
        .collect()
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

pub fn attach_run(image: &MainImage, site: usize) -> Option<ButtonKit> {
    let run = decode(image, site, RUN_DECODE);
    let slot_calls: Vec<usize> = (0..run.len())
        .filter(|&index| is_slot_call(&run[index]))
        .collect();

    let target = |index: usize| slot_target(image, &run[index]);
    let next_slot_call = |after: usize| slot_calls.iter().copied().find(|&index| index > after);

    let new = target(*slot_calls.get(BUTTON_NEW_CALL)?)?;
    let variant = target(*slot_calls.get(VARIANT_CALL)?)?;

    let mulss: Vec<usize> = (0..run.len())
        .filter(|&index| mulss_constant(image, &run[index]).is_some())
        .collect();
    let (&first_mulss, &second_mulss) = (mulss.first()?, mulss.get(1)?);

    let scale_call = run.get(first_mulss.checked_sub(1)?)?;

    if scale_call.mnemonic() != Mnemonic::Call || scale_call.op0_kind() != OpKind::NearBranch64 {
        return None;
    }

    let size_at = next_slot_call(first_mulss)?;
    let size = target(size_at)?;

    let mut centring = [0; CENTRING_CALLS];
    let mut previous = size_at;

    for setter in &mut centring {
        previous = next_slot_call(previous)?;
        *setter = target(previous)?;
    }

    let icon_id_at = (0..run.len()).find(|&index| {
        let instruction = &run[index];

        index > first_mulss
            && instruction.mnemonic() == Mnemonic::Mov
            && instruction.op0_register() == Register::EDI
            && instruction.op1_kind() == OpKind::Immediate32
    })?;
    let svg_at = *slot_calls.iter().rev().find(|&&index| index < icon_id_at)?;
    let location = run[..svg_at]
        .iter()
        .rev()
        .find(|instruction| {
            instruction.mnemonic() == Mnemonic::Lea && instruction.op0_register() == Register::RSI
        })?
        .ip_rel_memory_address() as usize;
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
        size,
        centring,
        scale: scale_call.near_branch64() as usize,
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

fn pushed_by(image: &MainImage, child: usize) -> Option<usize> {
    let calls: Vec<usize> = decode(image, child, CHILD_DECODE)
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

fn sticker_into_any(image: &MainImage, site: usize) -> Option<(usize, usize)> {
    let run = decode(image, site, STICKER_DECODE);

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

        Some((
            slot_target(image, call)?,
            lea.ip_rel_memory_address() as usize,
        ))
    })
}

fn composer_vector(image: &MainImage) -> Option<(usize, usize)> {
    let slot_loop = SLOT_LOOP.parse::<Pattern>().ok()?;
    let init = BUTTONS_INIT.parse::<Pattern>().ok()?;

    let Located::At(loop_at) = image.locate(&slot_loop) else {
        return None;
    };
    let (from, around) = image.code_around(loop_at, COMPOSER_REACH)?;

    let [init_at] = init.find_all(around)[..] else {
        return None;
    };
    let lea_at = init_at.checked_sub(BUTTONS_LEA_BACK)?;
    let offset = read_i32(around, lea_at + BUTTONS_OFFSET_AT)?;
    let offset_bytes = offset
        .to_le_bytes()
        .map(|byte| format!("{byte:02x}"))
        .join(" ");

    let push_pattern = format!("48 8d bc 24 {offset_bytes} 4c 89 e6 e8")
        .parse::<Pattern>()
        .ok()?;
    let pushes: Vec<usize> = push_pattern
        .find_all(around)
        .into_iter()
        .filter_map(|at| {
            let call = from + at + push_pattern.len() - 1;
            let displacement = read_i32(around, at + push_pattern.len())?;

            Some((call + 5).wrapping_add_signed(displacement as isize))
        })
        .collect();
    let (&push, others) = pushes.split_first()?;

    if others.iter().any(|&other| other != push) {
        return None;
    }

    let children_pattern = format!(
        "0f 10 84 24 {offset_bytes} 0f 29 02 31 db 48 8d bc 24 ? ? ? ? 48 8d b4 24 ? ? ? ? ff 15"
    )
    .parse::<Pattern>()
    .ok()?;
    let [children_at] = children_pattern.find_all(around)[..] else {
        return None;
    };

    let children = from + children_at + children_pattern.len() - 2;

    Some((children, push))
}

pub fn resolve(image: &MainImage) -> Option<ComposerButton> {
    let (children, push) = composer_vector(image)?;
    let children_call = decode(image, children, 6).into_iter().next()?;
    let children_original = slot_target(image, &children_call)?;

    let mut kit = agreed(image, ATTACH_KEY, |site| attach_run(image, site))?;
    let (into_any, into_any_location) =
        agreed(image, STICKER_KEY, |site| sticker_into_any(image, site))?;

    kit.into_any = into_any;
    kit.into_any_location = into_any_location;

    let names = icon_names(image)?;
    let icon = icon_index(names, ICON)?;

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
        COMPOSER_VARIANT,
        u32::from(spec.selected),
    );
    function::<SizeFn>(kit.size)(first.at(), second.at(), scale * spec.size);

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
    function::<VariantFn>(kit.variant)(second.at(), first.at(), COMPOSER_VARIANT, 0);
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
            function::<PushFn>(button.push)(buttons, element.at());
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
    use super::*;

    #[test]
    fn the_composer_patterns_parse() {
        for pattern in [SLOT_LOOP, BUTTONS_INIT, CLICK_STORE] {
            assert!(pattern.parse::<Pattern>().is_ok(), "{pattern}");
        }
    }

    #[test]
    fn the_handler_is_shared_forever() {
        let shared = handler();

        assert_eq!(unsafe { *shared }, SHARED_FOREVER);
        assert_eq!(handler(), shared);
    }
}
