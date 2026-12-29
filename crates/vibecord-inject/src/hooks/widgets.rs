use std::{ffi::c_void, sync::OnceLock};

use iced_x86::{Instruction, Mnemonic, OpKind, Register};

use super::{
    asm::{decode_at, is_slot_call, slot_call_target},
    ffi::{ClickVtable, Scratch, Shared, function, leaked_handler},
    settings_view::{self, MessageDefault, message_hash, static_default},
    silent_typing_button::button_kit,
};
use crate::{image::MainImage, scan::Pattern};

const RUN_DECODE: usize = 0x800;
const CHILD_DECODE: usize = 0x80;
const SETTER_DECODE: usize = 0x100;
const KEY_TO_SCALE_CALL: usize = 2;
const LOCATION_TO_SVG_CALL: usize = 3;
const LENGTH_BYTES: usize = 8;
const INSET_BYTES: usize = 4 * LENGTH_BYTES;
const INSET_TOP_TO_LEFT: usize = 3 * LENGTH_BYTES;
const LENGTH_DECODE: usize = 0x30;
const CLICK_STORE: &str = "4c 89 bb ? ? ? ? 48 8d 05 ? ? ? ? 48 89 83";
const CLICK_SLOT_AT: usize = 3;
const BUTTON_NEW_CALL: usize = 1;
const VARIANT_CALL: usize = 2;
const CENTRING_CALLS: usize = 3;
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

pub(super) struct IconButton {
    pub(super) id: &'static str,
    pub(super) label_key: &'static str,
    pub(super) label_text: &'static str,
    pub(super) selected: bool,
    pub(super) size: f32,
    pub(super) shift: f32,
    pub(super) icon_size: f32,
    pub(super) icon: IconPath,
    pub(super) colour: u32,
    pub(super) vtable: &'static ClickVtable,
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
pub(super) struct IconPath {
    pub(super) ptr: *const u8,
    pub(super) len: usize,
}

type PushFn = extern "C-unwind" fn(*mut u8, *mut u8);
type NewFn = extern "C-unwind" fn(*mut u8, *const u8, usize, *mut u8) -> *mut u8;
type VariantFn = extern "C-unwind" fn(*mut u8, *mut u8, u32, u32) -> *mut u8;
type SizeFn = extern "C-unwind" fn(*mut u8, *mut u8, f32) -> *mut u8;
type StyleFn = extern "C-unwind" fn(*mut u8, *mut u8) -> *mut u8;
type ScaleFn = extern "C-unwind" fn() -> f32;
type KeyedScaleFn = extern "C-unwind" fn(*const c_void) -> f32;
type MakeFn = extern "C-unwind" fn(*mut u8, *const c_void) -> *mut u8;

pub(super) type IconPathFn = extern "C-unwind" fn(u32) -> IconPath;

type PathFn = extern "C-unwind" fn(*mut u8, *mut u8, *const u8, usize) -> *mut u8;
type ColourFn = extern "C-unwind" fn(*mut u8, *mut u8, u32) -> *mut u8;
type CombineFn = extern "C-unwind" fn(*mut u8, *mut u8, *mut u8) -> *mut u8;
type IntoAnyFn = extern "C-unwind" fn(*mut u8, *mut u8, *const c_void) -> *mut u8;
type Translate =
    extern "C-unwind" fn(*mut u8, *const u8, usize, u64, *const MessageDefault) -> *mut u8;

static SCALE: OnceLock<ScaleCall> = OnceLock::new();
static HANDLER: OnceLock<usize> = OnceLock::new();

extern "C-unwind" fn current_scale() -> f32 {
    SCALE.get().map_or(1.0, |call| {
        let key = call
            .key
            .map_or(std::ptr::null(), |key| key as *const c_void);

        function::<KeyedScaleFn>(call.function)(key)
    })
}

pub(super) fn publish_scale(call: ScaleCall) {
    let _ = SCALE.set(call);
}

fn read_f32(image: &MainImage, address: usize) -> Option<f32> {
    let bytes = image.readable(address, 4)?;

    Some(f32::from_le_bytes(bytes.try_into().ok()?))
}

fn read_i32(code: &[u8], at: usize) -> Option<i32> {
    Some(i32::from_le_bytes(code.get(at..at + 4)?.try_into().ok()?))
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

fn sets_colour_arguments(arguments: &[Instruction]) -> bool {
    let sets_svg = arguments.iter().any(|instruction| {
        instruction.op_count() > 0
            && instruction.op0_kind() == OpKind::Register
            && instruction.op0_register() == Register::RSI
    });
    let sets_colour = arguments.iter().any(|instruction| {
        instruction.op_count() > 0
            && instruction.op0_kind() == OpKind::Register
            && matches!(instruction.op0_register(), Register::EDX | Register::RDX)
    });

    sets_svg && sets_colour
}

pub fn attach_run(image: &MainImage, site: usize) -> Option<ButtonKit> {
    let run = decode_at(image, site, RUN_DECODE);
    let slot_calls: Vec<usize> = (0..run.len())
        .filter(|&index| is_slot_call(&run[index]))
        .collect();

    let target = |index: usize| slot_call_target(image, &run[index]);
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
    let colour_at = slot_calls
        .windows(2)
        .find(|pair| pair[0] >= svg_size_at && sets_colour_arguments(&run[pair[0] + 1..pair[1]]))
        .map(|pair| pair[1])?;
    let hover_at = next_slot_call(colour_at)?;
    let child_at = next_slot_call(hover_at)?;

    let click_slot = slot_calls
        .iter()
        .filter(|&&index| index > child_at)
        .filter_map(|&index| click_slot(image, target(index)?))
        .next()?;

    let inset_left = slot_calls
        .iter()
        .filter(|&&index| index > variant_at && index < first_mulss)
        .find_map(|&index| inset_left(image, target(index)?, size))
        .or_else(|| {
            left_of_inset(
                &run[variant_at + 1..first_mulss],
                &decode_at(image, size, LENGTH_DECODE),
            )
        });

    Some(ButtonKit {
        new,
        variant,
        variant_value,
        size,
        inset_left,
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

    let function = slot_call_target(image, call)?;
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

fn pushed_by(image: &MainImage, child: usize) -> Option<usize> {
    let calls: Vec<usize> = decode_at(image, child, CHILD_DECODE)
        .iter()
        .take_while(|instruction| instruction.mnemonic() != Mnemonic::Ret)
        .filter(|instruction| is_slot_call(instruction))
        .filter_map(|instruction| slot_call_target(image, instruction))
        .collect();

    match calls.as_slice() {
        [_convert, push] => Some(*push),
        _ => None,
    }
}

fn handler() -> *const usize {
    *HANDLER.get_or_init(|| leaked_handler(0_usize) as *mut Shared<usize> as usize) as *const usize
}

pub(super) fn build_icon_button(kit: ButtonKit, out: *mut u8, spec: &IconButton) -> bool {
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

#[cfg(test)]
mod tests {
    use super::{
        super::{asm::decode, ffi::SHARED_FOREVER},
        *,
    };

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
    fn skips_a_theme_deref_call_before_the_svg_colour_setter() {
        let theme_deref = decode(&[0x48, 0x8d, 0xbc, 0x24, 0x70, 0x02, 0x00, 0x00], 0x1000);
        let colour_setter = decode(
            &[
                0x8b, 0x90, 0xb0, 0x06, 0x00, 0x00, 0x48, 0x8d, 0xbc, 0x24, 0x80, 0x20, 0x00, 0x00,
                0x48, 0x8d, 0xb4, 0x24, 0x90, 0x05, 0x00, 0x00,
            ],
            0x1000,
        );

        assert!(!sets_colour_arguments(&theme_deref));
        assert!(sets_colour_arguments(&colour_setter));
    }

    #[test]
    fn the_handler_is_shared_forever() {
        let shared = handler();

        assert_eq!(unsafe { *shared }, SHARED_FOREVER);
        assert_eq!(handler(), shared);
    }
}
