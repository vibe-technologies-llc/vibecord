use std::{
    ffi::c_void,
    panic::catch_unwind,
    sync::{
        OnceLock,
        atomic::{AtomicUsize, Ordering},
    },
};

use super::plugin_switches;
use crate::{
    hook::{HookError, InlineHook},
    image::{Located, MainImage},
    registry::Hook,
    scan::Pattern,
};

const TRENDING_KEY: &[u8] = b"GIF_PICKER_RESULT_TYPE_TRENDING_GIFS";
const FAVOURITES_KEY: &[u8] = b"CATEGORY_FAVORITE";
const FRONT_LIST_ID: &[u8] = b"gif-front-list";

const TILE_TITLE: &str = "0f b6 46 ? 85 c0 74 ? 83 f8 01 75";
const TILE_TITLE_KIND_AT: usize = 3;
const TILE_TITLE_JUMP_AT: usize = 7;
const TILE_TITLE_SEARCH: usize = 0x40;
const FAVOURITES_ARM_REACH: usize = 0x40;

const SELECT_TILE: &str = "41 57 41 56 41 55 41 54 53 48 81 ec ? ? ? ? 48 89 cb 49 89 d7 49 89 \
                           f4 49 89 fe e8 ? ? ? ? 49 6b cc";
const SELECT_TILES_CALL_AT: usize = 28;
const SELECT_STRIDE_AT: usize = 36;
const TILES_GETTER: &str = "48 8b 87 ? ? ? ? 83 f8 01";
const KIND_SWITCH: &str = "0f b6 44 24 ? 85 c0 74";
const KIND_SWITCH_JUMP_AT: usize = 8;
const KIND_SWITCH_SEARCH: usize = 0x100;
const FAVOURITES_VIEW_STORE: &str = "41 c6 86 ? ? ? ? 04";
const FAVOURITES_RESULT_STORE: &str = "41 c6 86 ? ? ? ? 01";
const STORE_OFFSET_AT: usize = 3;

const RENDER_PROLOGUE: &str = "55 41 57 41 56 41 55 41 54 53 48 81 ec 00 10 00 00 48 c7 04 24 00 \
                               00 00 00 48 81 ec ? ? 00 00 49 89 ce 49 89 f7";
const RENDER_SEARCH: usize = 0x2000;
const VIEW_TEST: [u8; 3] = [0x41, 0x80, 0xbf];
const VIEW_TEST_SEARCH: usize = 0x100;

const REL32: usize = 4;
const FRONT_VIEW: u8 = 0;
const NO_RESULT_YET: u8 = 0xff;
const FAVOURITES_KIND: u8 = 0;
const BETTER_GIF_PICKER: &str = "better-gif-picker";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PickerKit {
    pub render: usize,
    pub select_tile: usize,
    pub tiles: usize,
    pub stride: usize,
    pub kind: usize,
    pub view: usize,
    pub result: usize,
}

struct Selection {
    start: usize,
    tiles: usize,
    stride: usize,
    view: usize,
    result: usize,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
struct Tiles {
    start: usize,
    len: usize,
}

static KIT: OnceLock<Option<PickerKit>> = OnceLock::new();
static RENDER_ORIGINAL: AtomicUsize = AtomicUsize::new(0);

type RenderFn = extern "C-unwind" fn(*mut c_void, *mut u8, *mut c_void, *mut c_void) -> usize;
type SelectTileFn = extern "C-unwind" fn(*mut u8, usize, *mut c_void, *mut c_void);
type TilesFn = extern "C-unwind" fn(*const u8) -> Tiles;

fn patterns<const N: usize>(texts: [&str; N]) -> Option<[Pattern; N]> {
    let parsed: Vec<Pattern> = texts
        .iter()
        .map(|text| text.parse().ok())
        .collect::<Option<_>>()?;

    parsed.try_into().ok()
}

fn read_i32(image: &MainImage, address: usize) -> Option<i32> {
    Some(i32::from_le_bytes(
        image.code(address, REL32)?.try_into().ok()?,
    ))
}

fn read_i8(image: &MainImage, address: usize) -> Option<i8> {
    Some(i8::from_le_bytes(image.code(address, 1)?.try_into().ok()?))
}

fn matches_at(image: &MainImage, address: usize, pattern: &Pattern) -> bool {
    image
        .code(address, pattern.len())
        .is_some_and(|code| pattern.matches(code))
}

fn store_offset(image: &MainImage, store: usize) -> Option<usize> {
    usize::try_from(read_i32(image, store + STORE_OFFSET_AT)?).ok()
}

fn only<T: PartialEq>(mut found: Vec<T>) -> Option<T> {
    found.dedup();

    match found.len() {
        1 => found.pop(),
        _ => None,
    }
}

pub fn tile_kind_offset(image: &MainImage) -> Option<usize> {
    let title: Pattern = TILE_TITLE.parse().ok()?;

    let favourites = image.lea_references(&image.find_data(FAVOURITES_KEY));

    let mut offsets: Vec<usize> = image
        .lea_references(&image.find_data(TRENDING_KEY))
        .into_iter()
        .filter_map(|site| {
            let (from, window) = image.code_before(site, TILE_TITLE_SEARCH)?;

            let switch = from + *title.find_all(window).last()?;

            let jump = read_i8(image, switch + TILE_TITLE_JUMP_AT)?;
            let arm = (switch + TILE_TITLE_JUMP_AT + 1).wrapping_add_signed(jump as isize);

            favourites
                .iter()
                .any(|&lea| (arm..arm + FAVOURITES_ARM_REACH).contains(&lea))
                .then(|| image.code(switch + TILE_TITLE_KIND_AT, 1))
                .flatten()
                .map(|kind| usize::from(kind[0]))
        })
        .collect();

    offsets.sort_unstable();

    only(offsets)
}

fn select_tile(image: &MainImage) -> Option<Selection> {
    let [select, getter, switch, view_store, result_store] = patterns([
        SELECT_TILE,
        TILES_GETTER,
        KIND_SWITCH,
        FAVOURITES_VIEW_STORE,
        FAVOURITES_RESULT_STORE,
    ])?;

    let Located::At(start) = image.locate(&select) else {
        return None;
    };

    let call_end = start + SELECT_TILES_CALL_AT + 1 + REL32;
    let tiles =
        call_end.wrapping_add_signed(read_i32(image, start + SELECT_TILES_CALL_AT + 1)? as isize);
    let stride = usize::from(image.code(start + SELECT_STRIDE_AT, 1)?[0]);

    if !matches_at(image, tiles, &getter) || stride == 0 {
        return None;
    }

    let body = image.code(start, KIND_SWITCH_SEARCH)?;
    let kind_switch = start + *switch.find_all(body).first()?;
    let jump = read_i8(image, kind_switch + KIND_SWITCH_JUMP_AT)?;

    let arm = (kind_switch + KIND_SWITCH_JUMP_AT + 1).wrapping_add_signed(jump as isize);

    if !matches_at(image, arm, &view_store) {
        return None;
    }

    let view = store_offset(image, arm)?;
    let after_view = arm + view_store.len();
    let arm_code = image.code(after_view, FAVOURITES_ARM_REACH)?;

    let result = store_offset(
        image,
        after_view + *result_store.find_all(arm_code).first()?,
    )?;

    Some(Selection {
        start,
        tiles,
        stride,
        view,
        result,
    })
}

fn reads_view(image: &MainImage, render: usize, view: usize) -> bool {
    let Ok(view) = u32::try_from(view) else {
        return false;
    };

    let mut test = VIEW_TEST.to_vec();

    test.extend_from_slice(&view.to_le_bytes());
    test.push(FRONT_VIEW);

    image
        .code(render, VIEW_TEST_SEARCH)
        .is_some_and(|code| code.windows(test.len()).any(|window| window == test))
}

fn picker_render(image: &MainImage, view: usize) -> Option<usize> {
    let prologue: Pattern = RENDER_PROLOGUE.parse().ok()?;

    let mut starts: Vec<usize> = image
        .lea_references(&image.find_data(FRONT_LIST_ID))
        .into_iter()
        .filter_map(|site| {
            let (from, window) = image.code_before(site, RENDER_SEARCH)?;

            Some(from + prologue.find_all(window).last()?)
        })
        .filter(|&start| reads_view(image, start, view))
        .collect();

    starts.sort_unstable();

    only(starts)
}

pub fn resolve(image: &MainImage) -> Option<PickerKit> {
    let kind = tile_kind_offset(image)?;
    let selection = select_tile(image)?;
    let render = picker_render(image, selection.view)?;

    (kind < selection.stride).then_some(PickerKit {
        render,
        select_tile: selection.start,
        tiles: selection.tiles,
        stride: selection.stride,
        kind,
        view: selection.view,
        result: selection.result,
    })
}

pub fn is_fresh(view: u8, result: u8) -> bool {
    view == FRONT_VIEW && result == NO_RESULT_YET
}

pub fn favourites_tile(kinds: impl IntoIterator<Item = u8>) -> Option<usize> {
    kinds.into_iter().position(|kind| kind == FAVOURITES_KIND)
}

unsafe fn favourites_to_open(kit: &PickerKit, picker: *mut u8) -> Option<usize> {
    let (view, result) = unsafe { (*picker.add(kit.view), *picker.add(kit.result)) };

    if !is_fresh(view, result) {
        return None;
    }

    let tiles_of: TilesFn = unsafe { std::mem::transmute::<usize, TilesFn>(kit.tiles) };
    let tiles = tiles_of(picker.cast_const());
    let first = tiles.start as *const u8;

    favourites_tile(
        (0..tiles.len).map(|index| unsafe { *first.add(index * kit.stride + kit.kind) }),
    )
}

fn opens_on_favourites() -> bool {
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

    const CODE_LEN: usize = 0x1000;
    const PATH: &str = "/opt/phoenix/bin/discord-phoenix";

    const TITLE_AT: usize = 0x20;
    const TRENDING_LEA_AT: usize = 0x30;
    const FAVOURITES_LEA_AT: usize = 0x40;
    const GETTER_AT: usize = 0x100;
    const SELECT_AT: usize = 0x200;
    const SWITCH_AT: usize = 0x240;
    const ARM_AT: usize = 0x260;
    const RESULT_STORE_AT: usize = 0x270;
    const RENDER_AT: usize = 0x400;
    const VIEW_TEST_AT: usize = 0x430;
    const FRONT_LEA_AT: usize = 0x500;

    const TRENDING_DATA_AT: usize = 0x10;
    const FAVOURITES_DATA_AT: usize = 0x80;
    const FRONT_DATA_AT: usize = 0xc0;

    const KIND: u8 = 0x31;
    const STRIDE: u8 = 0x38;
    const VIEW: u32 = 0x48e;
    const RESULT: u32 = 0x48f;

    const SELECT_PROLOGUE: [u8; 28] = [
        0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x53, 0x48, 0x81, 0xec, 0x90, 0x00, 0x00,
        0x00, 0x48, 0x89, 0xcb, 0x49, 0x89, 0xd7, 0x49, 0x89, 0xf4, 0x49, 0x89, 0xfe,
    ];
    const RENDER_START: [u8; 38] = [
        0x55, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x53, 0x48, 0x81, 0xec, 0x00, 0x10,
        0x00, 0x00, 0x48, 0xc7, 0x04, 0x24, 0x00, 0x00, 0x00, 0x00, 0x48, 0x81, 0xec, 0xf8, 0x09,
        0x00, 0x00, 0x49, 0x89, 0xce, 0x49, 0x89, 0xf7,
    ];

    struct Layout {
        favourites_arm: bool,
        render_reads_view: bool,
    }

    const WHOLE: Layout = Layout {
        favourites_arm: true,
        render_reads_view: true,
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

    fn image_over(memory: &mut [u8], layout: &Layout) -> MainImage {
        let code = memory.as_ptr() as usize;
        let data = code + CODE_LEN;

        put(memory, CODE_LEN + TRENDING_DATA_AT, TRENDING_KEY);
        put(memory, CODE_LEN + FAVOURITES_DATA_AT, FAVOURITES_KEY);
        put(memory, CODE_LEN + FRONT_DATA_AT, FRONT_LIST_ID);

        let title_jump = (FAVOURITES_LEA_AT - (TITLE_AT + TILE_TITLE_JUMP_AT + 1)) as u8;

        put(
            memory,
            TITLE_AT,
            &[
                0x0f, 0xb6, 0x46, KIND, 0x85, 0xc0, 0x74, title_jump, 0x83, 0xf8, 0x01, 0x75, 0x10,
            ],
        );
        lea(memory, code, TRENDING_LEA_AT, data + TRENDING_DATA_AT);
        lea(memory, code, FAVOURITES_LEA_AT, data + FAVOURITES_DATA_AT);

        put(
            memory,
            GETTER_AT,
            &[
                0x48, 0x8b, 0x87, 0xb0, 0x00, 0x00, 0x00, 0x83, 0xf8, 0x01, 0xc3,
            ],
        );

        put(memory, SELECT_AT, &SELECT_PROLOGUE);
        put(memory, SELECT_AT + SELECT_TILES_CALL_AT, &[0xe8]);
        put(
            memory,
            SELECT_AT + SELECT_TILES_CALL_AT + 1,
            &relative(
                code + SELECT_AT + SELECT_TILES_CALL_AT + 1 + REL32,
                code + GETTER_AT,
            ),
        );
        put(
            memory,
            SELECT_AT + SELECT_STRIDE_AT - 3,
            &[0x49, 0x6b, 0xcc, STRIDE],
        );

        let switch_jump = (ARM_AT - (SWITCH_AT + KIND_SWITCH_JUMP_AT + 1)) as u8;

        put(
            memory,
            SWITCH_AT,
            &[0x0f, 0xb6, 0x44, 0x24, 0x41, 0x85, 0xc0, 0x74, switch_jump],
        );
        if layout.favourites_arm {
            put(memory, ARM_AT, &byte_store(VIEW, 4));
        }
        put(memory, RESULT_STORE_AT, &byte_store(RESULT, 1));

        put(memory, RENDER_AT, &RENDER_START);
        if layout.render_reads_view {
            let mut test = VIEW_TEST.to_vec();

            test.extend_from_slice(&VIEW.to_le_bytes());
            test.push(0);
            put(memory, VIEW_TEST_AT, &test);
        }
        lea(memory, code, FRONT_LEA_AT, data + FRONT_DATA_AT);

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
                tiles: code + GETTER_AT,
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
    fn a_render_reading_another_field_is_not_taken() {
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
}
