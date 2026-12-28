use std::{
    ffi::c_void,
    sync::{
        OnceLock,
        atomic::{AtomicUsize, Ordering},
    },
};

use iced_x86::{Instruction, MemorySize, Mnemonic, OpKind, Register};
use parking_lot::Mutex;

use super::{
    asm::{self, WORD, byte_store, only_after_dedup, register_copy},
    gif_favourites::{self, MOST_TILES, SWITCH_LEN, read_at},
    kits::{KitId, Kits},
    plugin_switches,
};
use crate::{
    hook::{HookError, InlineHook},
    image::{Located, MainImage},
    parts::Part,
    registry::{Found, Hook, Need},
};

const FRONT_LOADER_ID: &[u8] = b"gif-picker-front-loader";
const RESULTS_STOP_ID: &[u8] = b"gif-results-stop";

const FRONT_PAGE: u8 = 0xff;
const MOST_EVENTS: usize = 0x40;
const OPEN_TILE_REACH: usize = 12;
const ARM_CALL_REACH: usize = 3;
const PAGE_STORE_AT: usize = SWITCH_LEN + 1;
const FAVOURITES_ARM_REACH: usize = 20;
const EMPTY_TEST_REACH: usize = 3;
const NOTIFY_LEN: usize = 4;
const HALF_ID: usize = size_of::<u32>();
const EVENT_LEN: usize = 0x40;
const NO_PICKER: u64 = 0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SharedTiles {
    pub field: usize,
    pub items: usize,
    pub len: usize,
    pub stride: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FavouritesCount {
    pub field: usize,
    pub count: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PageChoice {
    page: usize,
    favourites_arm: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct OpenTile {
    index_slot: usize,
    tiles: SharedTiles,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OpenTileEvent {
    pub tag: u8,
    pub index: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HostKit {
    pub render: usize,
    pub handle: usize,
    pub event: OpenTileEvent,
    pub tiles: SharedTiles,
    pub favourites: Option<FavouritesCount>,
    pub kind: usize,
    pub page: usize,
    pub entity: usize,
}

struct Handler {
    start: usize,
    event: OpenTileEvent,
    tiles: SharedTiles,
    favourites: Option<FavouritesCount>,
    page: usize,
    entity: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Visit {
    picker: u64,
    awaiting_favourites_on: Option<u8>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Seen {
    picker: u64,
    page: u8,
    favourites_tile: Option<usize>,
    favourites_loaded: bool,
}

#[repr(C, align(16))]
struct Event([u8; EVENT_LEN]);

static KIT: OnceLock<HostKit> = OnceLock::new();
static RENDER_ORIGINAL: AtomicUsize = AtomicUsize::new(0);
static VISIT: Mutex<Visit> = Mutex::new(Visit::to(NO_PICKER));

type RenderFn = extern "C-unwind" fn(*mut u8, *mut c_void) -> usize;
type HandleFn = extern "C-unwind" fn(*mut u8, *const Event, *mut c_void);

impl Visit {
    const fn to(picker: u64) -> Self {
        Self {
            picker,
            awaiting_favourites_on: None,
        }
    }

    fn tile_to_open(&mut self, seen: &Seen, wanted: impl FnOnce() -> bool) -> Option<usize> {
        if self.picker != seen.picker {
            if seen.page != FRONT_PAGE {
                *self = Self::to(seen.picker);

                return None;
            }

            let tile = seen.favourites_tile.filter(|_| wanted())?;

            *self = Self::to(seen.picker);

            return Some(tile);
        }

        let opened = self.awaiting_favourites_on?;

        if seen.page == opened && !seen.favourites_loaded {
            return None;
        }

        self.awaiting_favourites_on = None;

        seen.favourites_tile.filter(|_| seen.page == opened)
    }
}

impl OpenTileEvent {
    fn at(self, index: usize) -> Event {
        let mut bytes = [0; EVENT_LEN];

        bytes[0] = self.tag;
        bytes[self.index..self.index + WORD].copy_from_slice(&index.to_le_bytes());

        Event(bytes)
    }
}

fn copies_of(argument: Register, code: &[Instruction]) -> Vec<Register> {
    let mut copies = vec![argument];

    for instruction in code
        .iter()
        .take_while(|instruction| instruction.mnemonic() != Mnemonic::Call)
    {
        if let Some((to, from)) = register_copy(instruction)
            && copies.contains(&from)
        {
            copies.push(to);
        }
    }

    copies
}

fn loaded_from(instruction: &Instruction, bases: &[Register]) -> Option<(Register, usize)> {
    (instruction.mnemonic() == Mnemonic::Mov
        && instruction.op0_kind() == OpKind::Register
        && instruction.op1_kind() == OpKind::Memory
        && bases.contains(&instruction.memory_base()))
    .then(|| {
        Some((
            instruction.op0_register(),
            asm::offset_from(instruction, instruction.memory_base())?,
        ))
    })
    .flatten()
}

fn event_slot(load: &Instruction) -> Option<usize> {
    (load.mnemonic() == Mnemonic::Movzx
        && load.op1_kind() == OpKind::Memory
        && load.memory_size() == MemorySize::UInt8)
        .then(|| asm::offset_from(load, Register::RSP))
        .flatten()
}

fn open_tile(arm: &[Instruction], picker: &[Register]) -> Option<OpenTile> {
    let arm = &arm[..arm.len().min(OPEN_TILE_REACH)];

    let multiply = arm.iter().find(|instruction| {
        instruction.mnemonic() == Mnemonic::Imul && instruction.op_count() == 3
    })?;
    let (product, index) = (multiply.op0_register(), multiply.op1_register());
    let stride = usize::try_from(multiply.try_immediate(2).ok()?).ok()?;

    let (_, index_slot) = arm
        .iter()
        .filter_map(|instruction| loaded_from(instruction, &[Register::RSP]))
        .find(|(loaded, _)| *loaded == index)?;
    let (list, field) = arm
        .iter()
        .find_map(|instruction| loaded_from(instruction, picker))?;

    let items = arm
        .iter()
        .filter(|instruction| {
            instruction.mnemonic() == Mnemonic::Add && instruction.op0_register() == product
        })
        .find_map(|instruction| asm::offset_from(instruction, list))?;
    let len = arm
        .iter()
        .filter(|instruction| {
            instruction.mnemonic() == Mnemonic::Cmp && instruction.op0_register() == index
        })
        .find_map(|instruction| asm::offset_from(instruction, list))?;

    Some(OpenTile {
        index_slot,
        tiles: SharedTiles {
            field,
            items,
            len,
            stride,
        },
    })
}

fn page_choice(code: &[Instruction], picker: &[Register]) -> Option<PageChoice> {
    only_after_dedup(
        code.windows(PAGE_STORE_AT + 1)
            .filter_map(|run| {
                let switch = gif_favourites::kind_switch(&run[..SWITCH_LEN])?;
                let store = byte_store(&run[PAGE_STORE_AT])?;

                (switch.base == Register::RSP
                    && run[SWITCH_LEN].mnemonic() == Mnemonic::Jne
                    && picker.contains(&store.base))
                .then_some(PageChoice {
                    page: store.field,
                    favourites_arm: switch.arm,
                })
            })
            .collect(),
    )
}

fn favourites_count(arm: &[Instruction], picker: &[Register]) -> Option<FavouritesCount> {
    let arm = &arm[..arm.len().min(FAVOURITES_ARM_REACH)];

    arm.windows(EMPTY_TEST_REACH).find_map(|run| {
        let (list, field) = loaded_from(&run[0], picker)?;
        let test = &run[EMPTY_TEST_REACH - 1];

        (test.mnemonic() == Mnemonic::Cmp
            && test.memory_size() == MemorySize::UInt64
            && test.try_immediate(1).ok() == Some(0))
        .then(|| {
            Some(FavouritesCount {
                field,
                count: asm::offset_from(test, list)?,
            })
        })
        .flatten()
    })
}

fn entity_field(code: &[Instruction], context: &[Register]) -> Option<usize> {
    only_after_dedup(
        code.windows(NOTIFY_LEN)
            .filter_map(|run| {
                let app = loaded_from(&run[0], context)?;
                let index = loaded_from(&run[1], context)?;
                let version = loaded_from(&run[2], context)?;

                (app == (Register::RDI, 0)
                    && index.0 == Register::ESI
                    && version == (Register::EDX, index.1 + HALF_ID)
                    && run[3].mnemonic() == Mnemonic::Call)
                    .then_some(index.1)
            })
            .collect(),
    )
}

fn goes_back_to_the_front(
    image: &MainImage,
    code: &[Instruction],
    arms: &[usize],
    page: usize,
) -> bool {
    arms.iter()
        .filter_map(|&arm| {
            from_address(code, arm)
                .iter()
                .take(ARM_CALL_REACH)
                .find_map(asm::direct_call_target)
        })
        .filter_map(|callee| image.function_code(callee))
        .any(|callee| {
            callee
                .iter()
                .filter_map(byte_store)
                .any(|store| store.field == page && store.value == u64::from(FRONT_PAGE))
        })
}

fn from_address(code: &[Instruction], address: usize) -> &[Instruction] {
    let at = code.partition_point(|instruction| (instruction.ip() as usize) < address);

    &code[at..]
}

fn handler_at(image: &MainImage, start: usize) -> Option<Handler> {
    let function = image.function_at(start)?;
    let code = image.function_code(start)?;
    let dispatch = asm::jump_tables(&code).into_iter().next()?;

    let event = event_slot(code.get(dispatch.at.checked_sub(1)?)?)?;

    let picker = copies_of(Register::RDI, &code);
    let context = copies_of(Register::RDX, &code);

    let arms: Vec<usize> = (0..MOST_EVENTS)
        .map_while(|tag| {
            asm::table_target(image, dispatch.table, tag).filter(|arm| function.contains(arm))
        })
        .collect();

    let (tag, opened) = only_after_dedup(
        arms.iter()
            .enumerate()
            .filter_map(|(tag, &arm)| Some((tag, open_tile(from_address(&code, arm), &picker)?)))
            .collect(),
    )?;
    let index = opened.index_slot.checked_sub(event)?;
    let choice = page_choice(&code, &picker)?;
    let entity = entity_field(&code, &context)?;

    (index > 0
        && index + WORD <= EVENT_LEN
        && goes_back_to_the_front(image, &code, &arms, choice.page))
    .then_some(Handler {
        start: function.start,
        event: OpenTileEvent {
            tag: u8::try_from(tag).ok()?,
            index,
        },
        tiles: opened.tiles,
        favourites: favourites_count(from_address(&code, choice.favourites_arm), &picker),
        page: choice.page,
        entity,
    })
}

fn event_handler(image: &MainImage) -> Option<Handler> {
    let sites = image.lea_references(&image.find_data(RESULTS_STOP_ID));

    let mut found: Vec<Handler> = image
        .functions_holding(&sites)
        .into_iter()
        .filter_map(|function| handler_at(image, function.start))
        .collect();

    match found.len() {
        1 => found.pop(),
        _ => None,
    }
}

fn host_render(image: &MainImage) -> Option<usize> {
    let sites = image.lea_references(&image.find_data(FRONT_LOADER_ID));

    let [body] = &image.functions_holding(&sites)[..] else {
        return None;
    };

    let slots = image.words_within(body.start..body.start + 1);

    let [render] = &image.functions_holding(&image.call_references(&slots))[..] else {
        return None;
    };

    Some(render.start)
}

fn reads(code: &[Instruction], bases: &[Register], offset: usize) -> bool {
    code.iter().any(|instruction| {
        bases.iter().any(|&base| {
            instruction.memory_base() == base && asm::offset_from(instruction, base) == Some(offset)
        })
    })
}

fn renders_the_same_picker(image: &MainImage, render: usize, handler: &Handler) -> bool {
    let Some(code) = image.function_code(render) else {
        return false;
    };

    reads(&code, &copies_of(Register::RDI, &code), handler.page)
        && reads(&code, &copies_of(Register::RSI, &code), handler.entity)
}

pub fn publish(kit: HostKit) {
    let _ = KIT.set(kit);
}

pub fn resolve(image: &MainImage) -> Option<HostKit> {
    let kind = gif_favourites::tile_kind_offset(image).part("kind")?;
    let render = host_render(image).part("render")?;
    let handler = event_handler(image).part("event handler")?;

    renders_the_same_picker(image, render, &handler)
        .then_some(())
        .part("picker and context of the render")?;

    (kind < handler.tiles.stride).then_some(HostKit {
        render,
        handle: handler.start,
        event: handler.event,
        tiles: handler.tiles,
        favourites: handler.favourites.part("favourites count"),
        kind,
        page: handler.page,
        entity: handler.entity,
    })
}

unsafe fn favourites_index(kit: &HostKit, picker: *const u8) -> Option<usize> {
    let list: *const u8 = unsafe { read_at(picker, kit.tiles.field) };

    if list.is_null() {
        return None;
    }

    let first: *const u8 = unsafe { read_at(list, kit.tiles.items) };
    let len: usize = unsafe { read_at(list, kit.tiles.len) };

    if first.is_null() || len > MOST_TILES {
        return None;
    }

    gif_favourites::favourites_tile(
        (0..len).map(|index| unsafe { *first.add(index * kit.tiles.stride + kit.kind) }),
    )
}

unsafe fn favourites_are_loaded(kit: &HostKit, picker: *const u8) -> bool {
    let Some(favourites) = kit.favourites else {
        return true;
    };

    let list: *const u8 = unsafe { read_at(picker, favourites.field) };

    !list.is_null() && unsafe { read_at::<usize>(list, favourites.count) } > 0
}

unsafe fn look_at(kit: &HostKit, picker: *const u8, context: *const u8) -> Seen {
    unsafe {
        Seen {
            picker: read_at(context, kit.entity),
            page: read_at(picker, kit.page),
            favourites_tile: favourites_index(kit, picker),
            favourites_loaded: favourites_are_loaded(kit, picker),
        }
    }
}

unsafe fn open_favourites(kit: &HostKit, picker: *mut u8, context: *mut c_void) {
    let seen = unsafe { look_at(kit, picker, context.cast::<u8>().cast_const()) };

    let tile = VISIT
        .lock()
        .tile_to_open(&seen, gif_favourites::opens_on_favourites);

    let Some(tile) = tile else {
        return;
    };

    let handle: HandleFn = unsafe { std::mem::transmute::<usize, HandleFn>(kit.handle) };

    handle(picker, &kit.event.at(tile), context);

    if !seen.favourites_loaded {
        VISIT.lock().awaiting_favourites_on = Some(unsafe { read_at(picker, kit.page) });
    }
}

extern "C-unwind" fn render_detour(picker: *mut u8, context: *mut c_void) -> usize {
    if let Some(kit) = KIT.get() {
        unsafe { open_favourites(kit, picker, context) };
    }

    let original: RenderFn =
        unsafe { std::mem::transmute::<usize, RenderFn>(RENDER_ORIGINAL.load(Ordering::Acquire)) };

    original(picker, context)
}

pub struct GifHostFavourites;

impl Hook for GifHostFavourites {
    fn id(&self) -> &'static str {
        "gif-picker-favourites-2"
    }

    fn summary(&self) -> &'static str {
        "the same for the newer GIF picker Phoenix has had since 2.0.101966 (Better GIF Picker)"
    }

    fn requires(&self) -> &'static [Need] {
        &[Need::Kit(KitId::GifHostPicker)]
    }

    fn locate(&self, _image: &MainImage, kits: &Kits, _found: &mut Found) -> Located {
        kits.gif_host_picker
            .map_or(Located::NotFound, |kit| Located::At(kit.render))
    }

    unsafe fn install(
        &self,
        target: *mut u8,
        _kits: &Kits,
        _found: &Found,
    ) -> Result<InlineHook, HookError> {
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
    use super::*;

    const AT: usize = 0x1000;
    const PICKER: [Register; 2] = [Register::RDI, Register::R15];
    const CONTEXT: [Register; 2] = [Register::RDX, Register::RBP];

    const OPEN_TILE_ARM: &str = "4c 8b 6c 24 58 49 8b 87 10 04 00 00 48 85 c0 0f 84 87 07 00 00 \
                                 49 6b cd 38 48 03 48 18 31 f6 4c 3b 68 20 48 0f 42 f1";
    const KIND_SWITCH: &str = "0f b6 84 24 61 08 00 00 85 c0 0f 84 4e 03 00 00 83 f8 01 0f 85 e7 \
                               03 00 00 41 c6 87 80 04 00 00 00";
    const FAVOURITES_ARM: &str = "b0 01 41 88 87 80 04 00 00 31 c9 49 89 8f b8 02 00 00 48 8d b4 \
                                  24 10 03 00 00 48 89 0e 48 c7 46 08 01 00 00 00 48 89 4e 10 88 \
                                  46 18 4c 89 ff 48 89 ea e8 1c 43 fb ff 49 8b 87 c0 03 00 00 31 \
                                  d2 48 83 78 28 00 0f 94 c2";
    const NOTIFY: &str = "48 8b 7d 00 8b 75 08 8b 55 0c ff 15 7c 64 57 0a";

    const FAVOURITES_PAGE: u8 = 1;
    const TILE: usize = 0;

    fn code(text: &str) -> Vec<Instruction> {
        let bytes: Vec<u8> = text
            .split_whitespace()
            .map(|byte| u8::from_str_radix(byte, 16).unwrap())
            .collect();

        asm::decode(&bytes, AT)
    }

    fn fresh(picker: u64) -> Seen {
        Seen {
            picker,
            page: FRONT_PAGE,
            favourites_tile: Some(TILE),
            favourites_loaded: true,
        }
    }

    #[test]
    fn reads_the_tile_list_from_the_arm_that_opens_a_tile() {
        assert_eq!(
            open_tile(&code(OPEN_TILE_ARM), &PICKER),
            Some(OpenTile {
                index_slot: 0x58,
                tiles: SharedTiles {
                    field: 0x410,
                    items: 0x18,
                    len: 0x20,
                    stride: 0x38,
                },
            })
        );
        assert_eq!(open_tile(&code(KIND_SWITCH), &PICKER), None);
    }

    #[test]
    fn reads_the_page_and_the_favourites_arm_from_the_kind_switch() {
        assert_eq!(
            page_choice(&code(KIND_SWITCH), &PICKER),
            Some(PageChoice {
                page: 0x480,
                favourites_arm: AT + 0x35e,
            })
        );
        assert_eq!(page_choice(&code(KIND_SWITCH), &CONTEXT), None);
    }

    #[test]
    fn reads_the_favourites_count_and_the_entity() {
        assert_eq!(
            favourites_count(&code(FAVOURITES_ARM), &PICKER),
            Some(FavouritesCount {
                field: 0x3c0,
                count: 0x28,
            })
        );
        assert_eq!(entity_field(&code(NOTIFY), &CONTEXT), Some(8));
        assert_eq!(entity_field(&code(NOTIFY), &PICKER), None);
    }

    #[test]
    fn the_event_carries_its_tag_and_the_tile() {
        let Event(bytes) = OpenTileEvent { tag: 2, index: 8 }.at(3);

        assert_eq!(
            bytes[..16],
            [2, 0, 0, 0, 0, 0, 0, 0, 3, 0, 0, 0, 0, 0, 0, 0]
        );
    }

    #[test]
    fn opens_each_picker_once_so_back_shows_the_tiles() {
        let mut visit = Visit::to(NO_PICKER);

        assert_eq!(visit.tile_to_open(&fresh(1), || true), Some(TILE));
        assert_eq!(visit.tile_to_open(&fresh(1), || true), None);
        assert_eq!(visit.tile_to_open(&fresh(2), || true), Some(TILE));
    }

    #[test]
    fn waits_for_the_tiles_and_the_plugin() {
        let mut visit = Visit::to(NO_PICKER);
        let without_tiles = Seen {
            favourites_tile: None,
            ..fresh(1)
        };

        assert_eq!(visit.tile_to_open(&without_tiles, || true), None);
        assert_eq!(visit.tile_to_open(&fresh(1), || false), None);
        assert_eq!(visit.tile_to_open(&fresh(1), || true), Some(TILE));
    }

    #[test]
    fn leaves_a_picker_that_was_moved_first_alone() {
        let mut visit = Visit::to(NO_PICKER);
        let searching = Seen {
            page: 4,
            ..fresh(1)
        };

        assert_eq!(visit.tile_to_open(&searching, || true), None);
        assert_eq!(visit.tile_to_open(&fresh(1), || true), None);
    }

    #[test]
    fn opens_the_tile_again_once_late_favourites_arrive() {
        let mut visit = Visit {
            picker: 1,
            awaiting_favourites_on: Some(FAVOURITES_PAGE),
        };
        let loading = Seen {
            page: FAVOURITES_PAGE,
            favourites_loaded: false,
            ..fresh(1)
        };
        let loaded = Seen {
            favourites_loaded: true,
            ..loading
        };

        assert_eq!(visit.tile_to_open(&loading, || true), None);
        assert_eq!(visit.tile_to_open(&loaded, || true), Some(TILE));
        assert_eq!(visit.tile_to_open(&loaded, || true), None);
    }

    #[test]
    fn late_favourites_do_not_undo_back() {
        let mut visit = Visit {
            picker: 1,
            awaiting_favourites_on: Some(FAVOURITES_PAGE),
        };
        let gone_back = Seen {
            favourites_loaded: false,
            ..fresh(1)
        };

        assert_eq!(visit.tile_to_open(&gone_back, || true), None);
        assert_eq!(visit.tile_to_open(&fresh(1), || true), None);
    }
}
