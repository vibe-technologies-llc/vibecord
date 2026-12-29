use std::{
    ffi::c_void,
    panic::{AssertUnwindSafe, catch_unwind},
    sync::OnceLock,
};

use iced_x86::{Instruction, Mnemonic, OpKind, Register};
use vibecord_control::known::silent_typing;

use super::{
    asm::{
        InlinePush, WORD, decode_at, decode_up_to, inline_push, is_slot_call, offset_from,
        push_inline, slot_call_target,
    },
    ffi::{ClickVtable, Original, Scratch, frame_entry, function},
    kits::{KitId, Kits},
    plugin_switches,
    settings_icon::{icon_index, icon_names},
    settings_view, svg_assets,
    theme_colours::{self, ThemeFields, ThemeNames},
    widgets::{self, ButtonKit, IconButton, IconPath, IconPathFn, attach_run, build_icon_button},
};
use crate::{
    hook::{HookError, InlineHook},
    image::{Located, MainImage},
    parts::Part,
    registry::{Found, Hook, Need},
};

const COMPOSER_REACH: usize = 0x8000;
const CHILDREN_REACH: usize = 0x2000;
const CHILDREN_CALL_REACH: usize = 6;
const INTO_ITER_REACH: usize = 16;
const ELEMENT_BYTES: usize = 32;
const ATTACH_KEY: &[u8] = b"CHAT_ATTACH_PLUS_BUTTON_A11Y_LABEL";
const STICKER_KEY: &[u8] = b"STICKER_BUTTON_LABEL";
const STICKER_DECODE: usize = 0x200;
const COPY_DECODE: usize = 0x40;
const LOCATION_TO_CALL: usize = 4;
const EVENING_SHIFT_PIXELS: f32 = -1.5;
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IntoIterLayout {
    pub buf: usize,
    pub ptr: usize,
    pub cap: usize,
    pub end: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChildrenCall {
    Vec,
    IntoIter(IntoIterLayout),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ComposerButton {
    pub children: usize,
    pub children_original: usize,
    pub children_call: ChildrenCall,
    pub push: InlinePush,
    pub kit: ButtonKit,
    pub icon: u16,
    pub back_icon: Option<u16>,
    pub theme: Option<ThemeFields>,
}

type ChildrenFn = extern "C-unwind" fn(*mut u8, *mut u8, *mut u8) -> *mut u8;
type IntoIterChildrenFn = extern "C-unwind" fn(*mut u8, *mut u8) -> *mut u8;

static CLICK_VTABLE: ClickVtable = ClickVtable::new(clicked);
static BACK_VTABLE: ClickVtable = ClickVtable::new(back_clicked);
static BUTTON: OnceLock<ComposerButton> = OnceLock::new();
static CHILDREN_ORIGINAL: Original<ChildrenFn> = Original::new();
static INTO_ITER_ORIGINAL: Original<IntoIterChildrenFn> = Original::new();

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

        let into_any = slot_call_target(image, call)?;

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

fn builds_into_iter_in_rsi(
    instructions: &[Instruction],
    at: usize,
    push: InlinePush,
) -> Option<(usize, IntoIterLayout)> {
    let cap_at = push.vec + push.layout.capacity;
    let items_at = push.vec + push.layout.items;
    let len_at = push.vec + push.layout.len;

    let first = instructions.get(at)?;

    if first.mnemonic() != Mnemonic::Mov
        || first.op0_kind() != OpKind::Register
        || first.op1_kind() != OpKind::Memory
        || offset_from(first, Register::RSP) != Some(cap_at)
    {
        return None;
    }

    let mut cap_reg = Some(first.op0_register());
    let mut items_reg = None;
    let mut len_reg = None;
    let mut shifted_len = None;
    let mut end_reg = None;
    let mut rsi_is_iter = false;
    let mut items_slots = Vec::new();
    let mut cap_slot = None;
    let mut end_slot = None;

    for instruction in instructions.iter().skip(at + 1).take(INTO_ITER_REACH) {
        if instruction.mnemonic() == Mnemonic::Call {
            if !is_slot_call(instruction) {
                return None;
            }

            let [buf, ptr] = items_slots[..] else {
                return None;
            };
            let (Some(cap), Some(end)) = (cap_slot, end_slot) else {
                return None;
            };

            let mut offsets = [buf, ptr, cap, end];

            offsets.sort_unstable();

            return (rsi_is_iter && offsets == [0, WORD, 2 * WORD, 3 * WORD]).then_some((
                instruction.ip() as usize,
                IntoIterLayout { buf, ptr, cap, end },
            ));
        }

        if instruction.mnemonic() == Mnemonic::Mov
            && instruction.op0_kind() == OpKind::Register
            && instruction.op1_kind() == OpKind::Memory
            && let Some(offset) = offset_from(instruction, Register::RSP)
        {
            let loaded = instruction.op0_register();

            if offset == items_at {
                items_reg = Some(loaded);
                continue;
            } else if offset == len_at {
                len_reg = Some(loaded);
                continue;
            }
        }

        if instruction.mnemonic() == Mnemonic::Shl
            && instruction.op0_kind() == OpKind::Register
            && instruction.op1_kind() == OpKind::Immediate8
            && Some(instruction.op0_register()) == len_reg
            && (1_usize << instruction.immediate8()) == push.stride
        {
            shifted_len = Some(instruction.op0_register());
            continue;
        }

        if instruction.mnemonic() == Mnemonic::Add
            && instruction.op0_kind() == OpKind::Register
            && instruction.op1_kind() == OpKind::Register
            && Some(instruction.op0_register()) == shifted_len
            && Some(instruction.op1_register()) == items_reg
        {
            end_reg = Some(instruction.op0_register());
            continue;
        }

        if instruction.mnemonic() == Mnemonic::Lea
            && instruction.op0_register() == Register::RSI
            && offset_from(instruction, Register::RSP).is_some()
        {
            rsi_is_iter = true;
            continue;
        }

        if rsi_is_iter
            && instruction.mnemonic() == Mnemonic::Mov
            && instruction.op0_kind() == OpKind::Memory
            && instruction.op1_kind() == OpKind::Register
            && let Some(slot) = offset_from(instruction, Register::RSI)
        {
            let source = Some(instruction.op1_register());

            if source == items_reg {
                items_slots.push(slot);
            } else if source == cap_reg {
                cap_slot = Some(slot);
            } else if source == end_reg {
                end_slot = Some(slot);
            }

            continue;
        }

        if instruction.op0_kind() == OpKind::Register {
            let written = instruction.op0_register();

            if written == Register::RSI {
                rsi_is_iter = false;
            }

            if Some(written) == cap_reg {
                cap_reg = None;
            }

            if Some(written) == items_reg {
                items_reg = None;
            }

            if Some(written) == end_reg {
                end_reg = None;
            }
        }
    }

    None
}

pub fn composer_at(image: &MainImage, site: usize) -> Option<(usize, ChildrenCall, InlinePush)> {
    let before = decode_up_to(image, site, COMPOSER_REACH)?;
    let after = decode_at(image, site, CHILDREN_REACH);

    let pushes: Vec<InlinePush> = (0..before.len())
        .filter_map(|at| inline_push(image, &before, at))
        .filter(|push| push.base == Register::RSP && push.stride == ELEMENT_BYTES)
        .collect();

    let calls: Vec<(usize, ChildrenCall, InlinePush)> = (0..after.len())
        .filter_map(|at| {
            pushes.iter().find_map(|&push| {
                copies_vec_to_rdx(&after, at, push.vec)
                    .map(|call| (call, ChildrenCall::Vec, push))
                    .or_else(|| {
                        builds_into_iter_in_rsi(&after, at, push)
                            .map(|(call, layout)| (call, ChildrenCall::IntoIter(layout), push))
                    })
            })
        })
        .collect();

    let [(children, children_call, push)] = calls[..] else {
        return None;
    };

    pushes
        .iter()
        .filter(|other| other.vec == push.vec)
        .all(|other| *other == push)
        .then_some((children, children_call, push))
}

pub fn publish(button: ComposerButton) {
    widgets::publish_scale(button.kit.scale_call);

    let _ = BUTTON.set(button);
}

pub fn resolve(image: &MainImage, theme_names: Option<&ThemeNames>) -> Option<ComposerButton> {
    let (children, children_call, push) =
        agreed(image, ATTACH_KEY, |site| composer_at(image, site)).part("children, push")?;
    let children_call_instruction = decode_at(image, children, 6)
        .into_iter()
        .next()
        .part("children call")?;
    let children_original =
        slot_call_target(image, &children_call_instruction).part("children original")?;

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
        children_call,
        push,
        kit,
        icon,
        back_icon: icon_index(names, BACK_ICON),
        theme: theme_colours::resolve(image, theme_names, children),
    })
}

fn flip_silent_typing(window: *mut c_void) {
    let enabled = !plugin_switches::is_on(silent_typing::ID);

    plugin_switches::set_enabled(silent_typing::ID, enabled);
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
    let silent = plugin_switches::is_on(silent_typing::ID);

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

frame_entry!(children_entry, [], rcx, children_detour);
frame_entry!(into_iter_entry, [], rdx, into_iter_detour);

extern "C-unwind" fn children_detour(
    out: *mut u8,
    div: *mut u8,
    buttons: *mut u8,
    frame: *const u8,
) -> *mut u8 {
    let original = CHILDREN_ORIGINAL.get();

    if let Some(button) = BUTTON.get() {
        let mut element = Scratch::new();

        let built = catch_unwind(AssertUnwindSafe(|| build(button, element.at(), frame)));

        if built.unwrap_or(false) {
            unsafe { push_inline(&button.push, buttons, element.at()) };
        }
    }

    original(out, div, buttons)
}

unsafe fn push_into_iter(
    push: &InlinePush,
    layout: IntoIterLayout,
    iter: *mut u8,
    element: *const u8,
) {
    let slot = |offset: usize| unsafe { iter.add(offset).cast::<usize>() };

    let buf = unsafe { slot(layout.buf).read() };
    let ptr = unsafe { slot(layout.ptr).read() };
    let cap = unsafe { slot(layout.cap).read() };
    let end = unsafe { slot(layout.end).read() };

    let Some(bytes) = end.checked_sub(buf) else {
        return;
    };

    if ptr != buf || !bytes.is_multiple_of(push.stride) {
        return;
    }

    let mut vec = [0_usize; 3];

    let raw = vec.as_mut_ptr().cast::<u8>();

    unsafe {
        raw.add(push.layout.capacity).cast::<usize>().write(cap);
        raw.add(push.layout.items).cast::<usize>().write(buf);
        raw.add(push.layout.len)
            .cast::<usize>()
            .write(bytes / push.stride);

        push_inline(push, raw, element);

        let new_cap = raw.add(push.layout.capacity).cast::<usize>().read();
        let new_buf = raw.add(push.layout.items).cast::<usize>().read();
        let new_len = raw.add(push.layout.len).cast::<usize>().read();

        slot(layout.buf).write(new_buf);
        slot(layout.ptr).write(new_buf);
        slot(layout.cap).write(new_cap);
        slot(layout.end).write(new_buf + new_len * push.stride);
    }
}

extern "C-unwind" fn into_iter_detour(div: *mut u8, iter: *mut u8, frame: *const u8) -> *mut u8 {
    let original = INTO_ITER_ORIGINAL.get();

    if let Some(button) = BUTTON.get()
        && let ChildrenCall::IntoIter(layout) = button.children_call
        && !iter.is_null()
    {
        let mut element = Scratch::new();

        let built = catch_unwind(AssertUnwindSafe(|| build(button, element.at(), frame)));

        if built.unwrap_or(false) {
            unsafe { push_into_iter(&button.push, layout, iter, element.at()) };
        }
    }

    original(div, iter)
}

pub struct SilentTypingButton;

impl Hook for SilentTypingButton {
    fn id(&self) -> &'static str {
        "silent-typing-button"
    }

    fn summary(&self) -> &'static str {
        "puts a Silent Typing switch among the message box's buttons (Silent Typing)"
    }

    fn requires(&self) -> &'static [Need] {
        &[Need::Kit(KitId::View), Need::Kit(KitId::ComposerButton)]
    }

    fn locate(&self, _image: &MainImage, kits: &Kits, _found: &mut Found) -> Located {
        kits.composer_button
            .map_or(Located::NotFound, |button| Located::At(button.children))
    }

    unsafe fn install(
        &self,
        target: *mut u8,
        _kits: &Kits,
        _found: &Found,
    ) -> Result<InlineHook, HookError> {
        let Some(button) = BUTTON.get() else {
            return Err(HookError::Unresolved { ip: target as u64 });
        };

        let entry = match button.children_call {
            ChildrenCall::Vec => {
                CHILDREN_ORIGINAL.set(button.children_original);

                children_entry as *const u8
            }

            ChildrenCall::IntoIter(_) => {
                INTO_ITER_ORIGINAL.set(button.children_original);

                into_iter_entry as *const u8
            }
        };

        let installed = unsafe { InlineHook::redirect_call(target, entry) }?;

        plugin_switches::refresh_in_background();

        Ok(installed)
    }
}

#[cfg(test)]
mod tests {
    use super::{
        super::asm::{VecLayout, decode},
        *,
    };

    const PUSH: InlinePush = InlinePush {
        grow: 0x1000,
        base: Register::RSP,
        vec: 0x188,
        layout: VecLayout {
            capacity: 0,
            items: 8,
            len: 16,
        },
        stride: ELEMENT_BYTES,
    };

    const INTO_ITER_CALL: [u8; 63] = [
        0x48, 0x8b, 0x8c, 0x24, 0x88, 0x01, 0x00, 0x00, 0x48, 0x8b, 0x94, 0x24, 0x90, 0x01, 0x00,
        0x00, 0x48, 0x8b, 0xbc, 0x24, 0x98, 0x01, 0x00, 0x00, 0x48, 0xc1, 0xe7, 0x05, 0x48, 0x01,
        0xd7, 0x48, 0x8d, 0xb4, 0x24, 0x90, 0x05, 0x00, 0x00, 0x48, 0x89, 0x16, 0x48, 0x89, 0x56,
        0x08, 0x48, 0x89, 0x4e, 0x10, 0x48, 0x89, 0x7e, 0x18, 0x48, 0x89, 0xc7, 0xff, 0x15, 0x00,
        0x01, 0x00, 0x00,
    ];

    #[test]
    fn reads_an_into_iter_children_call_and_rejects_wrong_stride_or_vec() {
        let code = decode(&INTO_ITER_CALL, 0x2000);
        let call_ip = code.last().unwrap().ip() as usize;

        assert_eq!(
            builds_into_iter_in_rsi(&code, 0, PUSH),
            Some((
                call_ip,
                IntoIterLayout {
                    buf: 0,
                    ptr: 8,
                    cap: 16,
                    end: 24,
                },
            ))
        );

        let mut wrong_stride = INTO_ITER_CALL;

        wrong_stride[27] = 0x04;

        assert_eq!(
            builds_into_iter_in_rsi(&decode(&wrong_stride, 0x2000), 0, PUSH),
            None
        );

        let wrong_vec = InlinePush { vec: 0x190, ..PUSH };

        assert_eq!(builds_into_iter_in_rsi(&code, 0, wrong_vec), None);
    }

    #[test]
    fn pushing_into_an_into_iter_appends_an_element_and_advances_end() {
        let mut storage = [[0_u8; ELEMENT_BYTES]; 3];

        let base = storage.as_mut_ptr() as usize;

        storage[0][0] = 0xaa;

        let layout = IntoIterLayout {
            buf: 0,
            ptr: 8,
            cap: 16,
            end: 24,
        };
        let mut iter = [base, base, 3, base + ELEMENT_BYTES];
        let element = [0xbb_u8; ELEMENT_BYTES];

        unsafe { push_into_iter(&PUSH, layout, iter.as_mut_ptr().cast(), element.as_ptr()) };

        assert_eq!(iter, [base, base, 3, base + 2 * ELEMENT_BYTES]);
        assert_eq!(storage[0][0], 0xaa);
        assert_eq!(storage[1], element);
    }
}
