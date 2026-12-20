use std::{
    ffi::c_void,
    ops::RangeInclusive,
    panic::catch_unwind,
    sync::{
        OnceLock,
        atomic::{AtomicUsize, Ordering},
    },
};

use iced_x86::{Instruction, MemorySize, Mnemonic, OpKind, Register};

use super::{
    asm::{decode, decode_at, last_before},
    plugin_switches,
};
use crate::{
    hook::{HookError, InlineHook},
    image::{Located, MainImage},
    parts::Part,
    registry::Hook,
    scan::Pattern,
};

const TRENDING_KEY: &[u8] = b"GIF_PICKER_RESULT_TYPE_TRENDING_GIFS";
const FAVOURITES_KEY: &[u8] = b"CATEGORY_FAVORITE";
const FRONT_LIST_ID: &[u8] = b"gif-front-list";

const TITLE_SEARCH: usize = 0x40;
const FAVOURITES_ARM_REACH: usize = 0x40;
pub const SWITCH_LEN: usize = 4;

const RENDER_PROLOGUE: &str = "55 41 57 41 56 41 55 41 54 53 48 81 ec 00 10 00 00 48 c7 04 24 00 \
                               00 00 00 48 81 ec";
const RENDER_SEARCH: usize = 0x4000;
const VIEW_TEST_SEARCH: usize = 0x100;

const SELECT_PROLOGUE: &str = "41 57 41 56 41 55 41 54 53 48 81 ec";
const FRAME_POINTER_PUSH: u8 = 0x55;
const SELECT_SEARCH: usize = 0x400;
const SELECT_BODY: usize = 0x1000;
const RESULT_STORE_REACH: usize = 0x80;
const VIEW_STORE_LEN: usize = 7;
const LONGEST_INSTRUCTION: usize = 15;
const REX_PREFIXES: RangeInclusive<u8> = 0x40..=0x4f;

const FRONT_VIEW: u8 = 0;
const NO_RESULT_YET: u8 = 0xff;
const FAVOURITES_KIND: u8 = 0;
const TRENDING_KIND: u64 = 1;
const FAVOURITES_VIEW: u8 = 4;
const FAVOURITES_RESULT: u64 = 1;
pub const MOST_TILES: usize = 0x100;
const BETTER_GIF_PICKER: &str = "better-gif-picker";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TileList {
    pub tag: usize,
    pub loaded: u64,
    pub start: usize,
    pub len: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PickerKit {
    pub render: usize,
    pub select_tile: usize,
    pub tiles: TileList,
    pub stride: usize,
    pub kind: usize,
    pub view: usize,
    pub result: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Selection {
    start: usize,
    tiles: TileList,
    stride: usize,
    result: usize,
}

pub struct KindSwitch {
    pub base: Register,
    field: usize,
    pub arm: usize,
}

pub struct ByteStore {
    pub base: Register,
    pub field: usize,
    pub value: u64,
}

#[derive(Default)]
struct TileRead {
    picker: Vec<Register>,
    index: Vec<Register>,
    loaded: Vec<(Register, usize)>,
    tag: Option<(usize, u64)>,
    stride: Option<usize>,
    product: Option<Register>,
    start: Option<usize>,
    len: Option<usize>,
}

static KIT: OnceLock<Option<PickerKit>> = OnceLock::new();
static RENDER_ORIGINAL: AtomicUsize = AtomicUsize::new(0);

type RenderFn = extern "C-unwind" fn(*mut c_void, *mut u8, *mut c_void, *mut c_void) -> usize;
type SelectTileFn = extern "C-unwind" fn(*mut u8, usize, *mut c_void, *mut c_void);

pub fn only<T: PartialEq>(mut found: Vec<T>) -> Option<T> {
    found.dedup();

    match found.len() {
        1 => found.pop(),
        _ => None,
    }
}

fn field(instruction: &Instruction) -> Option<usize> {
    (instruction.memory_index() == Register::None)
        .then(|| usize::try_from(instruction.memory_displacement64()).ok())
        .flatten()
}

pub fn register_copy(instruction: &Instruction) -> Option<(Register, Register)> {
    (instruction.mnemonic() == Mnemonic::Mov
        && instruction.op0_kind() == OpKind::Register
        && instruction.op1_kind() == OpKind::Register
        && instruction.op0_register().is_gpr64())
    .then(|| (instruction.op0_register(), instruction.op1_register()))
}

fn reads_register(instruction: &Instruction, operand: u32) -> Option<Register> {
    (instruction.op_kind(operand) == OpKind::Register)
        .then(|| widened(instruction.op_register(operand)))
}

fn widened(register: Register) -> Register {
    if register.is_gpr32() {
        Register::RAX + (register as u32 - Register::EAX as u32)
    } else {
        register
    }
}

pub fn kind_switch(run: &[Instruction]) -> Option<KindSwitch> {
    let [load, test, jump, compare] = run else {
        return None;
    };

    let value = reads_register(load, 0)?;

    let loads_a_byte = load.mnemonic() == Mnemonic::Movzx
        && load.op1_kind() == OpKind::Memory
        && load.memory_size() == MemorySize::UInt8;
    let tests_it = test.mnemonic() == Mnemonic::Test
        && reads_register(test, 0) == Some(value)
        && reads_register(test, 1) == Some(value);
    let compares_trending = compare.mnemonic() == Mnemonic::Cmp
        && reads_register(compare, 0) == Some(value)
        && compare.try_immediate(1).ok() == Some(TRENDING_KIND);

    (loads_a_byte && tests_it && jump.mnemonic() == Mnemonic::Je && compares_trending)
        .then(|| {
            Some(KindSwitch {
                base: load.memory_base(),
                field: field(load)?,
                arm: usize::try_from(jump.near_branch_target()).ok()?,
            })
        })
        .flatten()
}

pub fn byte_store(instruction: &Instruction) -> Option<ByteStore> {
    (instruction.mnemonic() == Mnemonic::Mov
        && instruction.op0_kind() == OpKind::Memory
        && instruction.memory_size() == MemorySize::UInt8)
        .then(|| {
            Some(ByteStore {
                base: instruction.memory_base(),
                field: field(instruction)?,
                value: instruction.try_immediate(1).ok()?,
            })
        })
        .flatten()
}

pub fn tile_kind_offset(image: &MainImage) -> Option<usize> {
    let favourites = image.lea_references(&image.find_data(FAVOURITES_KEY));

    let mut offsets: Vec<usize> = image
        .lea_references(&image.find_data(TRENDING_KEY))
        .into_iter()
        .filter_map(|site| image.code_before(site, TITLE_SEARCH))
        .flat_map(|(from, window)| {
            (0..window.len()).flat_map(move |skip| {
                decode(&window[skip..], from + skip)
                    .windows(SWITCH_LEN)
                    .filter_map(kind_switch)
                    .collect::<Vec<_>>()
            })
        })
        .filter(|switch| {
            favourites
                .iter()
                .any(|&lea| (switch.arm..switch.arm + FAVOURITES_ARM_REACH).contains(&lea))
        })
        .map(|switch| switch.field)
        .collect();

    offsets.sort_unstable();

    only(offsets)
}

fn front_view_test(instructions: &[Instruction]) -> Option<usize> {
    let mut picker = vec![Register::RSI];

    for instruction in instructions {
        if let Some((to, from)) = register_copy(instruction)
            && picker.contains(&from)
        {
            picker.push(to);
        }

        let tests_front_view = instruction.mnemonic() == Mnemonic::Cmp
            && instruction.op0_kind() == OpKind::Memory
            && instruction.memory_size() == MemorySize::UInt8
            && picker.contains(&instruction.memory_base())
            && instruction.try_immediate(1).ok() == Some(u64::from(FRONT_VIEW));

        if tests_front_view {
            return field(instruction);
        }
    }

    None
}

fn picker_render(image: &MainImage) -> Option<(usize, usize)> {
    let prologue: Pattern = RENDER_PROLOGUE.parse().ok()?;

    let mut found: Vec<(usize, usize)> = image
        .lea_references(&image.find_data(FRONT_LIST_ID))
        .into_iter()
        .filter_map(|site| last_before(image, site, RENDER_SEARCH, &prologue))
        .filter_map(|start| {
            Some((
                start,
                front_view_test(&decode_at(image, start, VIEW_TEST_SEARCH))?,
            ))
        })
        .collect();

    found.sort_unstable();

    only(found)
}

fn view_store(view: usize) -> Option<Pattern> {
    let [a, b, c, d] = u32::try_from(view).ok()?.to_le_bytes();

    format!("c6 ? {a:02x} {b:02x} {c:02x} {d:02x} {FAVOURITES_VIEW:02x}")
        .parse()
        .ok()
}

fn favourites_store(image: &MainImage, hit: usize, view: usize) -> Option<Instruction> {
    let prefixed = image
        .code(hit.checked_sub(1)?, 1)
        .is_some_and(|byte| REX_PREFIXES.contains(&byte[0]));
    let at = if prefixed { hit - 1 } else { hit };

    let store = decode_at(image, at, LONGEST_INSTRUCTION)
        .into_iter()
        .next()?;

    let stored = byte_store(&store)?;

    (store.next_ip() as usize == hit + VIEW_STORE_LEN
        && stored.field == view
        && stored.value == u64::from(FAVOURITES_VIEW))
    .then_some(store)
}

fn restores_what_it_saves(image: &MainImage, start: usize) -> bool {
    let body = decode_at(image, start, SELECT_BODY);

    let saved = body
        .iter()
        .take_while(|instruction| instruction.mnemonic() == Mnemonic::Push)
        .count();
    let Some(ret) = body
        .iter()
        .position(|instruction| instruction.mnemonic() == Mnemonic::Ret)
    else {
        return false;
    };
    let restored = body[..ret]
        .iter()
        .rev()
        .take_while(|instruction| instruction.mnemonic() == Mnemonic::Pop)
        .count();

    saved > 0 && saved == restored
}

fn function_start(image: &MainImage, site: usize) -> Option<usize> {
    let prologue: Pattern = SELECT_PROLOGUE.parse().ok()?;

    let saved_registers = last_before(image, site, SELECT_SEARCH, &prologue)?;
    let frame_pointer = image
        .code(saved_registers.checked_sub(1)?, 1)
        .is_some_and(|byte| byte[0] == FRAME_POINTER_PUSH);

    let start = if frame_pointer {
        saved_registers - 1
    } else {
        saved_registers
    };

    restores_what_it_saves(image, start).then_some(start)
}

impl TileRead {
    fn field_in(&self, register: Option<Register>) -> Option<usize> {
        let register = register?;

        self.loaded
            .iter()
            .rev()
            .find(|(loaded, _)| *loaded == register)
            .map(|&(_, field)| field)
    }

    fn follow(&mut self, instruction: &Instruction) {
        if let Some((to, from)) = register_copy(instruction) {
            if self.picker.contains(&from) {
                self.picker.push(to);
            }

            if self.index.contains(&from) {
                self.index.push(to);
            }

            return;
        }

        let first = reads_register(instruction, 0);
        let second = reads_register(instruction, 1);

        match instruction.mnemonic() {
            Mnemonic::Mov => {
                let Some(to) = first else {
                    return;
                };

                self.loaded.retain(|&(loaded, _)| loaded != to);

                if instruction.op1_kind() == OpKind::Memory
                    && to == instruction.op0_register()
                    && self.picker.contains(&instruction.memory_base())
                    && let Some(field) = field(instruction)
                {
                    self.loaded.push((to, field));
                }
            }

            Mnemonic::Cmp if second.is_some_and(|register| self.index.contains(&register)) => {
                self.len = self.len.or(self.field_in(first));
            }

            Mnemonic::Cmp => {
                if let Ok(value) = instruction.try_immediate(1)
                    && let Some(field) = self.field_in(first)
                {
                    self.tag = self.tag.or(Some((field, value)));
                }
            }

            Mnemonic::Imul if second.is_some_and(|register| self.index.contains(&register)) => {
                if let Ok(stride) = instruction.try_immediate(2) {
                    self.stride = usize::try_from(stride).ok();
                    self.product = first;
                    self.index.retain(|&register| Some(register) != first);
                }
            }

            Mnemonic::Add if first.is_some() && first == self.product => {
                self.start = self.start.or(self.field_in(second));
            }

            _ => {}
        }
    }

    fn of(instructions: &[Instruction]) -> Option<(TileList, usize, Vec<Register>)> {
        let mut read = TileRead {
            picker: vec![Register::RDI],
            index: vec![Register::RSI],
            ..TileRead::default()
        };

        for instruction in instructions
            .iter()
            .take_while(|instruction| instruction.mnemonic() != Mnemonic::Call)
        {
            read.follow(instruction);
        }

        let (tag, loaded) = read.tag?;
        let stride = read.stride.filter(|&stride| stride > 0)?;

        Some((
            TileList {
                tag,
                loaded,
                start: read.start?,
                len: read.len?,
            },
            stride,
            read.picker,
        ))
    }
}

fn selection_at(image: &MainImage, hit: usize, view: usize) -> Option<Selection> {
    let store = favourites_store(image, hit, view)?;
    let at = store.ip() as usize;
    let start = function_start(image, at)?;

    let before = decode_at(image, start, at - start);

    if before.last()?.next_ip() as usize != at {
        return None;
    }

    before
        .windows(SWITCH_LEN)
        .filter_map(kind_switch)
        .find(|switch| switch.arm == at && switch.base == Register::RSP)?;

    let (tiles, stride, picker) = TileRead::of(&before)?;

    if !picker.contains(&store.memory_base()) {
        return None;
    }

    let result = decode_at(image, store.next_ip() as usize, RESULT_STORE_REACH)
        .iter()
        .filter_map(byte_store)
        .find(|stored| {
            stored.base == store.memory_base()
                && stored.value == FAVOURITES_RESULT
                && stored.field != view
        })?
        .field;

    Some(Selection {
        start,
        tiles,
        stride,
        result,
    })
}

fn select_tile(image: &MainImage, view: usize) -> Option<Selection> {
    let store = view_store(view)?;

    let found: Vec<Selection> = image
        .find_all(&store)
        .into_iter()
        .filter_map(|hit| selection_at(image, hit, view))
        .collect();

    only(found)
}

pub fn resolve(image: &MainImage) -> Option<PickerKit> {
    let kind = tile_kind_offset(image).part("kind")?;
    let (render, view) = picker_render(image).part("render, view")?;
    let selection = select_tile(image, view).part("selection")?;

    (kind < selection.stride).then_some(PickerKit {
        render,
        select_tile: selection.start,
        tiles: selection.tiles,
        stride: selection.stride,
        kind,
        view,
        result: selection.result,
    })
}

pub fn is_fresh(view: u8, result: u8) -> bool {
    view == FRONT_VIEW && result == NO_RESULT_YET
}

pub fn favourites_tile(kinds: impl IntoIterator<Item = u8>) -> Option<usize> {
    kinds.into_iter().position(|kind| kind == FAVOURITES_KIND)
}

pub unsafe fn read_at<T: Copy>(picker: *const u8, offset: usize) -> T {
    unsafe { picker.add(offset).cast::<T>().read_unaligned() }
}

unsafe fn loaded_tiles(list: &TileList, picker: *const u8) -> Option<(*const u8, usize)> {
    let tag: u64 = unsafe { read_at(picker, list.tag) };
    let first: *const u8 = unsafe { read_at(picker, list.start) };
    let len: usize = unsafe { read_at(picker, list.len) };

    (tag == list.loaded && !first.is_null() && len <= MOST_TILES).then_some((first, len))
}

unsafe fn favourites_to_open(kit: &PickerKit, picker: *mut u8) -> Option<usize> {
    let (view, result) = unsafe { (*picker.add(kit.view), *picker.add(kit.result)) };

    if !is_fresh(view, result) {
        return None;
    }

    let (first, len) = unsafe { loaded_tiles(&kit.tiles, picker.cast_const()) }?;

    favourites_tile((0..len).map(|index| unsafe { *first.add(index * kit.stride + kit.kind) }))
}

pub fn opens_on_favourites() -> bool {
    catch_unwind(|| plugin_switches::is_on_without_waiting(BETTER_GIF_PICKER)).unwrap_or(false)
}

extern "C-unwind" fn render_detour(
    out: *mut c_void,
    picker: *mut u8,
    window: *mut c_void,
    cx: *mut c_void,
) -> usize {
    if let Some(Some(kit)) = KIT.get()
        && let Some(index) = unsafe { favourites_to_open(kit, picker) }
        && opens_on_favourites()
    {
        let select: SelectTileFn =
            unsafe { std::mem::transmute::<usize, SelectTileFn>(kit.select_tile) };

        select(picker, index, window, cx);
    }

    let original: RenderFn =
        unsafe { std::mem::transmute::<usize, RenderFn>(RENDER_ORIGINAL.load(Ordering::Acquire)) };

    original(out, picker, window, cx)
}

pub struct GifFavourites;

impl Hook for GifFavourites {
    fn id(&self) -> &'static str {
        "gif-picker-favourites"
    }

    fn summary(&self) -> &'static str {
        "opens the GIF picker on the favourites instead of the trending and category tiles \
         (Better GIF Picker)"
    }

    fn locate(&self, image: &MainImage) -> Located {
        KIT.get_or_init(|| resolve(image))
            .map_or(Located::NotFound, |kit| Located::At(kit.render))
    }

    unsafe fn install(&self, target: *mut u8) -> Result<InlineHook, HookError> {
        let installed = unsafe {
            InlineHook::install_with(target, render_detour as *const u8, |trampoline| {
                RENDER_ORIGINAL.store(trampoline as usize, Ordering::Release);
            })
        }?;

        plugin_switches::refresh_in_background();

        Ok(installed)
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    const CODE_LEN: usize = 0x4000;
    const PATH: &str = "/opt/phoenix/bin/discord-phoenix";

    const TITLE_AT: usize = 0x20;
    const TRENDING_LEA_AT: usize = 0x38;
    const FAVOURITES_ARM_AT: usize = 0x40;
    const FAVOURITES_LEA_AT: usize = 0x48;
    const RENDER_AT: usize = 0x400;
    const VIEW_TEST_AT: usize = 0x430;
    const FRONT_LEA_AT: usize = 0x500;
    const SELECT_AT: usize = 0x600;
    const SWITCH_AT: usize = 0x650;
    const STORE_AT: usize = 0x680;
    const RESULT_STORE_AT: usize = 0x6a0;
    const EPILOGUE_AT: usize = 0x6c0;

    const TRENDING_DATA_AT: usize = 0x10;
    const FAVOURITES_DATA_AT: usize = 0x80;
    const FRONT_DATA_AT: usize = 0xc0;

    const KIND: u8 = 0x31;
    const STRIDE: u8 = 0x38;
    const VIEW: u32 = 0x48e;
    const RESULT: u32 = 0x48f;
    const TAG: u8 = 0xb0;
    const START: u8 = 0xc0;
    const LEN: u8 = 0xc8;

    const RENDER_START: [u8; 38] = [
        0x55, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x53, 0x48, 0x81, 0xec, 0x00, 0x10,
        0x00, 0x00, 0x48, 0xc7, 0x04, 0x24, 0x00, 0x00, 0x00, 0x00, 0x48, 0x81, 0xec, 0xf8, 0x09,
        0x00, 0x00, 0x49, 0x89, 0xce, 0x49, 0x89, 0xf7,
    ];
    const SELECT_START: [u8; 75] = [
        0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x53, 0x48, 0x81, 0xec, 0x90, 0x00, 0x00,
        0x00, 0x48, 0x89, 0xcb, 0x49, 0x89, 0xd7, 0x49, 0x89, 0xf4, 0x49, 0x89, 0xfe, 0x48, 0x8b,
        0x87, TAG, 0x00, 0x00, 0x00, 0x48, 0x8b, 0x8f, LEN, 0x00, 0x00, 0x00, 0xba, 0x08, 0x00,
        0x00, 0x00, 0x48, 0x83, 0xf8, 0x01, 0x75, 0x07, 0x49, 0x8b, 0x96, START, 0x00, 0x00, 0x00,
        0x49, 0x6b, 0xf4, STRIDE, 0x48, 0x01, 0xd6, 0x4c, 0x39, 0xe1, 0xe8, 0x00, 0x00, 0x00, 0x00,
    ];
    const EPILOGUE: [u8; 17] = [
        0x48, 0x81, 0xc4, 0x90, 0x00, 0x00, 0x00, 0x5b, 0x41, 0x5c, 0x41, 0x5d, 0x41, 0x5e, 0x41,
        0x5f, 0xc3,
    ];

    struct Layout {
        favourites_arm: bool,
        render_reads_view: bool,
        frame_pointer_before_select: bool,
    }

    const WHOLE: Layout = Layout {
        favourites_arm: true,
        render_reads_view: true,
        frame_pointer_before_select: false,
    };

    fn put(buffer: &mut [u8], at: usize, bytes: &[u8]) {
        buffer[at..at + bytes.len()].copy_from_slice(bytes);
    }

    fn relative(from_next: usize, to: usize) -> [u8; 4] {
        (to.wrapping_sub(from_next) as i32).to_le_bytes()
    }

    fn lea(memory: &mut [u8], code: usize, at: usize, target: usize) {
        put(memory, at, &[0x48, 0x8d, 0x35]);
        put(memory, at + 3, &relative(code + at + 7, target));
    }

    fn byte_store(offset: u32, value: u8) -> Vec<u8> {
        let mut store = vec![0x41, 0xc6, 0x86];

        store.extend_from_slice(&offset.to_le_bytes());
        store.push(value);
        store
    }

    fn kind_switch(memory: &mut [u8], at: usize, load: &[u8], arm: usize) {
        let jump_at = at + load.len() + 2;
        let short = (arm - (jump_at + 2)) as u8;

        put(memory, at, load);
        put(memory, at + load.len(), &[0x85, 0xc0, 0x74, short]);
        put(
            memory,
            jump_at + 2,
            &[0x83, 0xf8, 0x01, 0x0f, 0x85, 0x00, 0x00, 0x00, 0x00],
        );
    }

    fn image_over(memory: &mut [u8], layout: &Layout) -> MainImage {
        let code = memory.as_ptr() as usize;
        let data = code + CODE_LEN;

        put(memory, CODE_LEN + TRENDING_DATA_AT, TRENDING_KEY);
        put(memory, CODE_LEN + FAVOURITES_DATA_AT, FAVOURITES_KEY);
        put(memory, CODE_LEN + FRONT_DATA_AT, FRONT_LIST_ID);

        kind_switch(
            memory,
            TITLE_AT,
            &[0x0f, 0xb6, 0x46, KIND],
            FAVOURITES_ARM_AT,
        );
        lea(memory, code, TRENDING_LEA_AT, data + TRENDING_DATA_AT);
        lea(memory, code, FAVOURITES_LEA_AT, data + FAVOURITES_DATA_AT);

        put(memory, RENDER_AT, &RENDER_START);

        if layout.render_reads_view {
            let mut test = vec![0x41, 0x80, 0xbf];

            test.extend_from_slice(&VIEW.to_le_bytes());
            test.push(FRONT_VIEW);
            put(memory, VIEW_TEST_AT, &test);
        }

        lea(memory, code, FRONT_LEA_AT, data + FRONT_DATA_AT);

        if layout.frame_pointer_before_select {
            put(memory, SELECT_AT - 1, &[FRAME_POINTER_PUSH]);
        }

        put(memory, SELECT_AT, &SELECT_START);
        kind_switch(
            memory,
            SWITCH_AT,
            &[0x0f, 0xb6, 0x44, 0x24, KIND + 0x10],
            STORE_AT,
        );

        if layout.favourites_arm {
            put(memory, STORE_AT, &byte_store(VIEW, FAVOURITES_VIEW));
        }

        put(memory, RESULT_STORE_AT, &byte_store(RESULT, 1));
        put(memory, EPILOGUE_AT, &EPILOGUE);

        let maps = format!(
            "{code:x}-{data:x} r-xp 0 00:00 1  {PATH}\n{data:x}-{end:x} r--p 0 00:00 1  {PATH}\n",
            end = data + CODE_LEN,
        );

        MainImage::from_maps(PathBuf::from(PATH), &maps).unwrap()
    }

    #[test]
    fn resolves_the_picker_from_its_keys_and_the_tile_selection() {
        let mut memory = vec![0x90_u8; CODE_LEN * 2];

        let image = image_over(&mut memory, &WHOLE);
        let code = memory.as_ptr() as usize;

        assert_eq!(
            resolve(&image),
            Some(PickerKit {
                render: code + RENDER_AT,
                select_tile: code + SELECT_AT,
                tiles: TileList {
                    tag: usize::from(TAG),
                    loaded: 1,
                    start: usize::from(START),
                    len: usize::from(LEN),
                },
                stride: usize::from(STRIDE),
                kind: usize::from(KIND),
                view: VIEW as usize,
                result: RESULT as usize,
            })
        );
    }

    #[test]
    fn a_selection_without_the_favourites_arm_is_not_taken() {
        let mut memory = vec![0x90_u8; CODE_LEN * 2];

        let image = image_over(
            &mut memory,
            &Layout {
                favourites_arm: false,
                ..WHOLE
            },
        );

        assert_eq!(resolve(&image), None);
    }

    #[test]
    fn a_render_that_never_tests_the_front_view_is_not_taken() {
        let mut memory = vec![0x90_u8; CODE_LEN * 2];

        let image = image_over(
            &mut memory,
            &Layout {
                render_reads_view: false,
                ..WHOLE
            },
        );

        assert_eq!(resolve(&image), None);
    }

    #[test]
    fn a_start_whose_pushes_outnumber_its_pops_is_not_taken() {
        let mut memory = vec![0x90_u8; CODE_LEN * 2];

        let image = image_over(
            &mut memory,
            &Layout {
                frame_pointer_before_select: true,
                ..WHOLE
            },
        );

        assert_eq!(resolve(&image), None);
    }

    #[test]
    fn only_a_picker_nobody_has_moved_is_fresh() {
        assert!(is_fresh(FRONT_VIEW, NO_RESULT_YET));
        assert!(!is_fresh(FRONT_VIEW, 1));
        assert!(!is_fresh(4, NO_RESULT_YET));
    }

    #[test]
    fn finds_the_favourites_tile_wherever_it_sits() {
        assert_eq!(favourites_tile([0, 1, 2, 2]), Some(0));
        assert_eq!(favourites_tile([1, 2, 0]), Some(2));
        assert_eq!(favourites_tile([2, 2, 2]), None);
        assert_eq!(favourites_tile([]), None);
    }

    #[test]
    fn tiles_are_read_only_once_the_list_has_loaded() {
        let list = TileList {
            tag: 0,
            loaded: 1,
            start: 8,
            len: 16,
        };
        let tiles = [0_u8; 4];
        let mut picker = [0_u64; 3];

        picker[1] = tiles.as_ptr() as u64;
        picker[2] = 4;

        let read = |picker: &[u64; 3]| unsafe { loaded_tiles(&list, picker.as_ptr().cast()) };

        assert_eq!(read(&picker), None);

        picker[0] = 1;

        assert_eq!(read(&picker), Some((tiles.as_ptr(), 4)));
    }
}
