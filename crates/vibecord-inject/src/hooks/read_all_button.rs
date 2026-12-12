use std::{
    ffi::c_void,
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{
        OnceLock,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
    time::Duration,
};

use iced_x86::{Decoder, DecoderOptions, Instruction, Mnemonic, OpKind};
use tracing::warn;
use vibecord_control::Client;

use super::{
    flex_style::PaddingFields,
    plugin_switches,
    settings_icon::{icon_index, icon_names},
    settings_page::settings_pages,
    settings_view::{self, MessageDefault, message_hash, static_default},
};
use crate::{
    hook::{HookError, InlineHook},
    image::{Located, MainImage},
    registry::Hook,
    scan::Pattern,
};

const HOME_FACE: &[u8] = b"home-face";
const RAIL_ITEM_PROLOGUE: &str =
    "55 41 57 41 56 41 55 41 54 53 48 81 ec 00 10 00 00 48 c7 04 24 00 00 00 00 48 81 ec ? ? 00 00";
const RAIL_ITEM_REACH: usize = 0x2000;
const ITEMS_READ: &str = "48 3b 96 ? ? 00 00 0f 83 ? ? ? ? 89 cd 49 89 d5 48 8b 86 ? ? 00 00 48 \
     89 d1 48 c1 e1 04 44 8b 34 08 41 83 fe ff";
const ITEMS_READ_REACH: usize = 0x200;
const ITEMS_LEN_AT: usize = 3;
const ITEMS_PTR_AT: usize = 21;
const ITEM_STRIDE: usize = 16;
const HOME_KIND: u32 = 0;
const DOWNLOAD_KEY: &[u8] = b"DOWNLOAD_APPS";
const TILE_PROLOGUE: &str = "55 41 57 41 56 41 55 41 54 53 48 81 ec ? ? 00 00 4c 89 4c 24 40 4c 89 \
     44 24 38 48 89 c8 49 89 d4 48 89 f3 48 89 7c 24 08 4c 8b b4 24";
const DOWNLOAD_DECODE: usize = 0x200;
const EXIT_DECODE: usize = 0x40;
const INTERACTIVITY_CALL: usize = 1;
const READ_ALL: &str = "read-all";
const READ_ALL_ACTION: &str = "read_all";
const BUTTON_ID: &str = "rail-vibecord-read-all";
const LABEL_KEY: &str = "VIBECORD_RAIL_READ_ALL";
const LABEL_TEXT: &str = "Read All";
const ICON: &str = "DoubleCheckmark";
const CONTROL_TIMEOUT: Duration = Duration::from_millis(500);
const ACTION_THREAD: &str = "vibecord-read-all";
const SHARED_FOREVER: usize = 1 << 40;
const SCRATCH_BYTES: usize = 0x1000;
const ELEMENT_BYTES: usize = 32;
const LABEL_WORDS: usize = 9;
const ARENA_POINTER_AT: usize = 8;
const REMS_TAG: u64 = 1;
const GAP_UNDER_HOME_REMS: f32 = 0.5;
const NO_LENGTH: u64 = 0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DownloadPath {
    pub tile: usize,
    pub interactivity: usize,
    pub handlers: usize,
    pub push: usize,
    pub into_any: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RailButton {
    pub rail_item: usize,
    pub items_len: usize,
    pub items_ptr: usize,
    pub path: DownloadPath,
    pub icon: u16,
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
struct ClickVtable {
    drop: extern "C" fn(*mut usize),
    size: usize,
    align: usize,
    call_once: Click,
    call_mut: Click,
    call: Click,
}

type Click = extern "C-unwind" fn(*const usize, *const c_void, *mut c_void, *mut c_void);
type RailItemFn = extern "C-unwind" fn(
    *mut u8,
    *mut u8,
    usize,
    usize,
    usize,
    usize,
    *mut c_void,
    *mut c_void,
) -> *mut u8;
type TileFn = extern "C-unwind" fn(
    *mut u8,
    *const usize,
    *const u8,
    usize,
    *const u8,
    usize,
    usize,
    *const usize,
    *mut c_void,
) -> *mut u8;
type InteractivityFn = extern "C-unwind" fn(*mut u8) -> *mut u8;
type PushFn = extern "C-unwind" fn(*mut u8, *const usize, *const ClickVtable);
type Restyle = extern "C-unwind" fn(*mut u8, *mut u8) -> *mut u8;
type Make = extern "C-unwind" fn(*mut u8, *const c_void) -> *mut u8;
type Combine = extern "C-unwind" fn(*mut u8, *mut u8, *mut u8) -> *mut u8;
type Translate =
    extern "C-unwind" fn(*mut u8, *const u8, usize, u64, *const MessageDefault) -> *mut u8;

extern "C" fn keep(_: *mut usize) {}

static CLICK_VTABLE: ClickVtable = ClickVtable {
    drop: keep,
    size: size_of::<usize>(),
    align: align_of::<usize>(),
    call_once: clicked,
    call_mut: clicked,
    call: clicked,
};
static NOT_SELECTED: u8 = 0;
static BUTTON: OnceLock<RailButton> = OnceLock::new();
static RAIL_ITEM_ORIGINAL: AtomicUsize = AtomicUsize::new(0);
static HANDLER: OnceLock<usize> = OnceLock::new();

fn function<T: Copy>(address: usize) -> T {
    unsafe { std::mem::transmute_copy::<usize, T>(&address) }
}

fn read_i32(image: &MainImage, address: usize) -> Option<usize> {
    let bytes = image.code(address, 4)?;

    usize::try_from(i32::from_le_bytes(bytes.try_into().ok()?)).ok()
}

fn read_word(image: &MainImage, address: usize) -> Option<usize> {
    let bytes = image.readable(address, size_of::<usize>())?;

    Some(usize::from_le_bytes(bytes.try_into().ok()?))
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

fn has_shape(image: &MainImage, at: usize, shape: &Pattern) -> bool {
    image
        .code(at, shape.len())
        .is_some_and(|code| shape.find_all(code) == [0])
}

fn rail_item(image: &MainImage) -> Option<usize> {
    let prologue = RAIL_ITEM_PROLOGUE.parse::<Pattern>().ok()?;

    let mut starts: Vec<usize> = image
        .lea_references(&image.find_data(HOME_FACE))
        .into_iter()
        .filter_map(|site| {
            let (from, window) = image.code_before(site, RAIL_ITEM_REACH)?;

            prologue.find_all(window).last().map(|offset| from + offset)
        })
        .collect();

    starts.sort_unstable();
    starts.dedup();

    match starts[..] {
        [start] => Some(start),
        _ => None,
    }
}

fn items_offsets(image: &MainImage, rail_item: usize) -> Option<(usize, usize)> {
    let read = ITEMS_READ.parse::<Pattern>().ok()?;
    let code = image.code(rail_item, ITEMS_READ_REACH)?;

    let [offset] = read.find_all(code)[..] else {
        return None;
    };

    let at = rail_item + offset;

    Some((
        read_i32(image, at + ITEMS_LEN_AT)?,
        read_i32(image, at + ITEMS_PTR_AT)?,
    ))
}

fn slot_target(image: &MainImage, call: &Instruction) -> Option<usize> {
    call.is_ip_rel_memory_operand()
        .then(|| read_word(image, call.ip_rel_memory_address() as usize))
        .flatten()
        .filter(|target| image.is_code(*target))
}

fn is_direct_call(instruction: &Instruction) -> bool {
    instruction.mnemonic() == Mnemonic::Call && instruction.op0_kind() == OpKind::NearBranch64
}

fn is_slot_call(instruction: &Instruction) -> bool {
    instruction.mnemonic() == Mnemonic::Call && instruction.is_ip_rel_memory_operand()
}

pub fn download_path_in(
    image: &MainImage,
    site: usize,
    tile_shape: &Pattern,
) -> Option<DownloadPath> {
    let instructions = decode(image, site, DOWNLOAD_DECODE);

    let tile_at = instructions.iter().position(|instruction| {
        is_direct_call(instruction)
            && has_shape(image, instruction.near_branch64() as usize, tile_shape)
    })?;
    let tile = instructions[tile_at].near_branch64() as usize;
    let after_tile = &instructions[tile_at + 1..];

    let interactivity_at = after_tile
        .iter()
        .enumerate()
        .filter(|(_, instruction)| is_slot_call(instruction))
        .nth(INTERACTIVITY_CALL)
        .map(|(index, _)| index)?;
    let interactivity = slot_target(image, &after_tile[interactivity_at])?;
    let after_interactivity = &after_tile[interactivity_at + 1..];

    let add_at = after_interactivity.iter().position(|instruction| {
        instruction.mnemonic() == Mnemonic::Add && instruction.op1_kind() == OpKind::Immediate32to64
    })?;
    let handlers = usize::try_from(after_interactivity[add_at].immediate32to64()).ok()?;
    let after_add = &after_interactivity[add_at + 1..];

    let push_at = after_add.iter().position(is_direct_call)?;
    let push = after_add[push_at].near_branch64() as usize;

    let exit = after_add[push_at + 1..]
        .iter()
        .find(|instruction| {
            instruction.mnemonic() == Mnemonic::Jmp
                && instruction.op0_kind() == OpKind::NearBranch64
        })?
        .near_branch64() as usize;
    let into_any = decode(image, exit, EXIT_DECODE)
        .iter()
        .find(|instruction| is_slot_call(instruction))
        .and_then(|call| slot_target(image, call))?;

    Some(DownloadPath {
        tile,
        interactivity,
        handlers,
        push,
        into_any,
    })
}

fn download_path(image: &MainImage) -> Option<DownloadPath> {
    let tile_shape = TILE_PROLOGUE.parse::<Pattern>().ok()?;

    let mut paths: Vec<DownloadPath> = image
        .lea_references(&image.find_data(DOWNLOAD_KEY))
        .into_iter()
        .filter_map(|site| download_path_in(image, site, &tile_shape))
        .collect();

    paths.dedup();

    match paths[..] {
        [path] => Some(path),
        _ => None,
    }
}

pub fn resolve(image: &MainImage) -> Option<RailButton> {
    let rail_item = rail_item(image)?;
    let (items_len, items_ptr) = items_offsets(image, rail_item)?;
    let icon = icon_names(image).and_then(|names| icon_index(names, ICON))?;

    Some(RailButton {
        rail_item,
        items_len,
        items_ptr,
        path: download_path(image)?,
        icon,
    })
}

fn is_home(button: &RailButton, model: *const u8, index: usize) -> bool {
    if model.is_null() {
        return false;
    }

    unsafe {
        let len = model.add(button.items_len).cast::<usize>().read_unaligned();
        let items = model
            .add(button.items_ptr)
            .cast::<*const u8>()
            .read_unaligned();

        index < len
            && !items.is_null()
            && items.add(index * ITEM_STRIDE).cast::<u32>().read() == HOME_KIND
    }
}

fn send_read_all() {
    let spawned = thread::Builder::new().name(ACTION_THREAD.into()).spawn(|| {
        if let Err(error) = Client::from_env(CONTROL_TIMEOUT)
            .and_then(|mut client| client.act(READ_ALL, READ_ALL_ACTION))
        {
            warn!(%error, "asking Read All to mark everything read failed");
        }
    });

    if let Err(error) = spawned {
        warn!(%error, "starting the Read All request failed");
    }
}

extern "C-unwind" fn clicked(
    _data: *const usize,
    _event: *const c_void,
    _window: *mut c_void,
    _app: *mut c_void,
) {
    let _ = catch_unwind(send_read_all);
}

fn handler() -> *const usize {
    *HANDLER.get_or_init(|| {
        let shared: &'static mut [usize; 3] =
            Box::leak(Box::new([SHARED_FOREVER, SHARED_FOREVER, 0]));

        shared.as_ptr() as usize
    }) as *const usize
}

fn read_all_tile(
    button: &RailButton,
    model: *mut u8,
    window: *mut c_void,
    cx: *mut c_void,
    out: *mut u8,
) {
    let Some(kit) = settings_view::kit() else {
        return;
    };
    let path = button.path;

    let mut label = [0_usize; LABEL_WORDS];

    function::<Translate>(kit.translate)(
        label.as_mut_ptr().cast(),
        LABEL_KEY.as_ptr(),
        LABEL_KEY.len(),
        message_hash(LABEL_KEY),
        &static_default(LABEL_TEXT),
    );
    label[3] = BUTTON_ID.as_ptr() as usize;
    label[4] = BUTTON_ID.len();
    label[5] = BUTTON_ID.as_ptr() as usize;
    label[6] = BUTTON_ID.len();
    label[7] = usize::from(button.icon);
    label[8] = cx as usize;

    let state = [
        &NOT_SELECTED as *const u8 as usize,
        &NOT_SELECTED as *const u8 as usize,
        window as usize,
        model as usize,
    ];
    let mut tile = Scratch::new();

    function::<TileFn>(path.tile)(
        tile.at(),
        state.as_ptr(),
        BUTTON_ID.as_ptr(),
        BUTTON_ID.len(),
        BUTTON_ID.as_ptr(),
        BUTTON_ID.len(),
        usize::from(button.icon),
        label.as_ptr(),
        cx,
    );

    let interactivity = function::<InteractivityFn>(path.interactivity)(tile.at());

    function::<PushFn>(path.push)(
        unsafe { interactivity.add(path.handlers) },
        handler(),
        &CLICK_VTABLE,
    );
    function::<Restyle>(path.into_any)(out, tile.at());
}

fn rems(value: f32) -> u64 {
    (u64::from(value.to_bits()) << 32) | REMS_TAG
}

fn space_above(div: *mut u8, padding: PaddingFields) {
    unsafe {
        let arena = div.add(ARENA_POINTER_AT).cast::<*mut u8>().read_unaligned();
        let style = arena.add(padding.style).cast::<*mut u8>().read_unaligned();

        style
            .add(padding.top)
            .cast::<u64>()
            .write_unaligned(rems(GAP_UNDER_HOME_REMS));

        for side in [padding.right(), padding.bottom(), padding.left()] {
            style.add(side).cast::<u64>().write_unaligned(NO_LENGTH);
        }
    }
}

fn stack_under_home(
    button: &RailButton,
    out: *mut u8,
    home: *mut u8,
    model: *mut u8,
    window: *mut c_void,
    cx: *mut c_void,
) {
    let Some(kit) = settings_view::kit() else {
        return;
    };
    let Some(flex) = kit.flex else {
        return;
    };
    let picks = kit.picks;

    let mut tile = Scratch::new();
    let mut first = Scratch::new();
    let mut second = Scratch::new();
    let mut row = Scratch::new();

    read_all_tile(button, model, window, cx, tile.at());

    function::<Make>(picks.div)(first.at(), picks.location as *const c_void);
    function::<Restyle>(picks.column[0])(second.at(), first.at());
    function::<Restyle>(flex.gutter)(first.at(), second.at());
    space_above(first.at(), flex.padding);
    function::<Combine>(picks.child)(second.at(), first.at(), tile.at());
    function::<Restyle>(kit.into_any)(row.at(), second.at());

    function::<Make>(picks.div)(first.at(), picks.location as *const c_void);
    function::<Restyle>(picks.column[0])(second.at(), first.at());
    function::<Restyle>(picks.column[1])(first.at(), second.at());
    function::<Combine>(picks.child)(second.at(), first.at(), home);
    function::<Combine>(picks.child)(first.at(), second.at(), row.at());
    function::<Restyle>(kit.into_any)(out, first.at());
}

fn wanted(button: &RailButton, model: *const u8, index: usize) -> bool {
    let ready = settings_view::kit().is_some_and(|kit| kit.flex.is_some());

    ready
        && is_home(button, model, index)
        && catch_unwind(|| plugin_switches::is_on(READ_ALL)).unwrap_or(false)
}

#[allow(clippy::too_many_arguments)]
extern "C-unwind" fn rail_item_detour(
    out: *mut u8,
    model: *mut u8,
    index: usize,
    fourth: usize,
    fifth: usize,
    sixth: usize,
    window: *mut c_void,
    cx: *mut c_void,
) -> *mut u8 {
    let original = function::<RailItemFn>(RAIL_ITEM_ORIGINAL.load(Ordering::Acquire));

    let Some(button) = BUTTON.get().filter(|button| wanted(button, model, index)) else {
        return original(out, model, index, fourth, fifth, sixth, window, cx);
    };

    let mut home = Scratch::new();

    original(home.at(), model, index, fourth, fifth, sixth, window, cx);

    let stacked = catch_unwind(AssertUnwindSafe(|| {
        stack_under_home(button, out, home.at(), model, window, cx)
    }));

    if stacked.is_err() {
        unsafe { out.copy_from_nonoverlapping(home.at(), ELEMENT_BYTES) };
    }

    out
}

pub struct ReadAllButton;

impl Hook for ReadAllButton {
    fn id(&self) -> &'static str {
        "read-all-button"
    }

    fn summary(&self) -> &'static str {
        "puts a Read All button under Home in the server list (Read All)"
    }

    fn locate(&self, image: &MainImage) -> Located {
        let view = settings_pages(image)
            .and_then(|pages| pages.view)
            .filter(|view| view.flex.is_some());

        if let Some(view) = view {
            settings_view::install_kit(view);
        }

        match resolve(image).filter(|_| view.is_some()) {
            Some(button) => {
                let _ = BUTTON.set(button);

                Located::At(button.rail_item)
            }
            None => Located::NotFound,
        }
    }

    unsafe fn install(&self, target: *mut u8) -> Result<InlineHook, HookError> {
        let installed = unsafe {
            InlineHook::install_with(target, rail_item_detour as *const u8, |trampoline| {
                RAIL_ITEM_ORIGINAL.store(trampoline as usize, Ordering::Release);
            })
        }?;

        plugin_switches::refresh_in_background();

        Ok(installed)
    }
}
