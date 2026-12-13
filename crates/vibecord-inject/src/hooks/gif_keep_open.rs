use std::{
    ffi::c_void,
    panic::catch_unwind,
    sync::{
        OnceLock,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
};

use super::plugin_switches;
use crate::{
    hook::{HookError, InlineHook},
    image::{Located, MainImage},
    registry::Hook,
    scan::Pattern,
};

const GIF_TAB: usize = 3;

const OPEN: &str = "55 41 57 41 56 41 55 41 54 53 48 81 ec ? ? ? ? 4c 89 c3 49 89 ce f3 0f 11 4c \
                    24 ? f3 0f 11 44 24 ? 49 89 d7 49 89 f4 49 89 fd 49 8b 30 48 8d 6c 24 ? 48 89 \
                    ef ff 15";
const OPEN_LOOKUP_CALL_AT: usize = 55;

const SEND: &str = "55 41 57 41 56 41 55 41 54 53 48 81 ec ? ? ? ? 4c 89 4c 24 08 44 89 c5 49 89 \
                    cc 49 89 d6 48 89 f3 49 89 fd 4c 8b bc 24 ? ? ? ? 49 8b 37 48 8d bc 24 ? ? ? \
                    ? ff 15";
const SEND_LOOKUP_CALL_AT: usize = 56;

const SLOT_CALL_LEN: usize = 6;
const DISP_AT: usize = 2;
const REL32: usize = 4;
const WORD: usize = size_of::<usize>();

const BETTER_GIF_PICKER: &str = "better-gif-picker";
const KEEP_OPEN: &str = "keep_open";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KeepOpenKit {
    pub open: usize,
    pub send: usize,
}

type OpenFn = extern "C-unwind" fn(
    *mut c_void,
    usize,
    *mut c_void,
    *mut c_void,
    *mut c_void,
    f32,
    f32,
) -> usize;
type SendFn = extern "C-unwind" fn(
    *mut c_void,
    *mut c_void,
    *mut c_void,
    *mut c_void,
    usize,
    *mut c_void,
    *mut c_void,
) -> usize;

static KIT: OnceLock<Option<KeepOpenKit>> = OnceLock::new();
static OPEN_ORIGINAL: AtomicUsize = AtomicUsize::new(0);
static SEND_ORIGINAL: AtomicUsize = AtomicUsize::new(0);
static ANCHOR: AtomicU64 = AtomicU64::new(0);
static ANCHORED: AtomicBool = AtomicBool::new(false);

fn gif_button_closure() -> String {
    format!(
        "41 57 41 56 53 48 89 cb 49 89 d6 49 89 f7 48 8b 7f 08 ff 15 ? ? ? ? 6a {GIF_TAB:02x} 5e \
         4c 89 ff 4c 89 f1 49 89 d8 5b 41 5e 41 5f ff 25"
    )
}

fn read_i32(image: &MainImage, address: usize) -> Option<i32> {
    Some(i32::from_le_bytes(
        image.code(address, REL32)?.try_into().ok()?,
    ))
}

fn read_word(image: &MainImage, address: usize) -> Option<usize> {
    Some(usize::from_le_bytes(
        image.readable(address, WORD)?.try_into().ok()?,
    ))
}

fn slot_of(image: &MainImage, call: usize) -> Option<usize> {
    let disp = read_i32(image, call + DISP_AT)?;

    Some((call + SLOT_CALL_LEN).wrapping_add_signed(disp as isize))
}

fn located(image: &MainImage, text: &str) -> Option<usize> {
    let pattern: Pattern = text.parse().ok()?;

    match image.locate(&pattern) {
        Located::At(address) => Some(address),
        _ => None,
    }
}

pub fn resolve(image: &MainImage) -> Option<KeepOpenKit> {
    let closure_pattern = gif_button_closure();
    let closure_len = closure_pattern.split_whitespace().count();

    let open = located(image, OPEN)?;
    let send = located(image, SEND)?;
    let closure = located(image, &closure_pattern)?;

    let opened_by_the_button = read_word(image, slot_of(image, closure + closure_len - 2)?)?;
    let open_lookup = slot_of(image, open + OPEN_LOOKUP_CALL_AT)?;
    let send_lookup = slot_of(image, send + SEND_LOOKUP_CALL_AT)?;

    (opened_by_the_button == open && open_lookup == send_lookup)
        .then_some(KeepOpenKit { open, send })
}

fn kit(image: &MainImage) -> Option<KeepOpenKit> {
    *KIT.get_or_init(|| resolve(image))
}

pub fn pack(x: f32, y: f32) -> u64 {
    (u64::from(x.to_bits()) << 32) | u64::from(y.to_bits())
}

pub fn unpack(anchor: u64) -> (f32, f32) {
    (
        f32::from_bits((anchor >> 32) as u32),
        f32::from_bits(anchor as u32),
    )
}

fn keeps_open() -> bool {
    catch_unwind(|| plugin_switches::is_switched_on_without_waiting(BETTER_GIF_PICKER, KEEP_OPEN))
        .unwrap_or(false)
}

fn open_original() -> OpenFn {
    unsafe { std::mem::transmute::<usize, OpenFn>(OPEN_ORIGINAL.load(Ordering::Acquire)) }
}

extern "C-unwind" fn open_detour(
    pane: *mut c_void,
    tab: usize,
    window_again: *mut c_void,
    window: *mut c_void,
    cx: *mut c_void,
    x: f32,
    y: f32,
) -> usize {
    if tab == GIF_TAB {
        ANCHOR.store(pack(x, y), Ordering::Relaxed);
        ANCHORED.store(true, Ordering::Release);
    }

    open_original()(pane, tab, window_again, window, cx, x, y)
}

extern "C-unwind" fn send_detour(
    pane: *mut c_void,
    gif: *mut c_void,
    query: *mut c_void,
    source: *mut c_void,
    flag: usize,
    window: *mut c_void,
    cx: *mut c_void,
) -> usize {
    let original: SendFn =
        unsafe { std::mem::transmute::<usize, SendFn>(SEND_ORIGINAL.load(Ordering::Acquire)) };

    let sent = original(pane, gif, query, source, flag, window, cx);

    if ANCHORED.load(Ordering::Acquire) && keeps_open() {
        let (x, y) = unpack(ANCHOR.load(Ordering::Relaxed));

        open_original()(pane, GIF_TAB, window, window, cx, x, y);
    }

    sent
}

pub struct GifPickerAnchor;

impl Hook for GifPickerAnchor {
    fn id(&self) -> &'static str {
        "gif-picker-anchor"
    }

    fn summary(&self) -> &'static str {
        "remembers where the GIF button opened the picker, so it can open again there after a \
         send (Better GIF Picker's keep_open)"
    }

    fn locate(&self, image: &MainImage) -> Located {
        kit(image).map_or(Located::NotFound, |kit| Located::At(kit.open))
    }

    unsafe fn install(&self, target: *mut u8) -> Result<InlineHook, HookError> {
        unsafe {
            InlineHook::install_with(target, open_detour as *const u8, |trampoline| {
                OPEN_ORIGINAL.store(trampoline as usize, Ordering::Release);
            })
        }
    }
}

pub struct GifPickerKeepOpen;

impl Hook for GifPickerKeepOpen {
    fn id(&self) -> &'static str {
        "gif-picker-keep-open"
    }

    fn summary(&self) -> &'static str {
        "opens the GIF picker again after a GIF from it is sent (Better GIF Picker's keep_open)"
    }

    fn locate(&self, image: &MainImage) -> Located {
        kit(image).map_or(Located::NotFound, |kit| Located::At(kit.send))
    }

    unsafe fn install(&self, target: *mut u8) -> Result<InlineHook, HookError> {
        if OPEN_ORIGINAL.load(Ordering::Acquire) == 0 {
            return Err(HookError::Unresolved { ip: target as u64 });
        }

        let installed = unsafe {
            InlineHook::install_with(target, send_detour as *const u8, |trampoline| {
                SEND_ORIGINAL.store(trampoline as usize, Ordering::Release);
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

    const CODE_LEN: usize = 0x400;
    const PATH: &str = "/opt/phoenix/bin/discord-phoenix";

    const CLOSURE_AT: usize = 0x20;
    const OPEN_AT: usize = 0x80;
    const SEND_AT: usize = 0x100;
    const BUTTON_SLOT_AT: usize = 0x10;
    const LOOKUP_SLOT_AT: usize = 0x20;
    const OTHER_SLOT_AT: usize = 0x28;

    const CLOSURE: [u8; 47] = [
        0x41, 0x57, 0x41, 0x56, 0x53, 0x48, 0x89, 0xcb, 0x49, 0x89, 0xd6, 0x49, 0x89, 0xf7, 0x48,
        0x8b, 0x7f, 0x08, 0xff, 0x15, 0xc3, 0xbf, 0xa9, 0x0b, 0x6a, 0x03, 0x5e, 0x4c, 0x89, 0xff,
        0x4c, 0x89, 0xf1, 0x49, 0x89, 0xd8, 0x5b, 0x41, 0x5e, 0x41, 0x5f, 0xff, 0x25, 0x00, 0x00,
        0x00, 0x00,
    ];
    const OPEN_CODE: [u8; 61] = [
        0x55, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x53, 0x48, 0x81, 0xec, 0xe8, 0x00,
        0x00, 0x00, 0x4c, 0x89, 0xc3, 0x49, 0x89, 0xce, 0xf3, 0x0f, 0x11, 0x4c, 0x24, 0x0c, 0xf3,
        0x0f, 0x11, 0x44, 0x24, 0x08, 0x49, 0x89, 0xd7, 0x49, 0x89, 0xf4, 0x49, 0x89, 0xfd, 0x49,
        0x8b, 0x30, 0x48, 0x8d, 0x6c, 0x24, 0x10, 0x48, 0x89, 0xef, 0xff, 0x15, 0x00, 0x00, 0x00,
        0x00,
    ];
    const SEND_CODE: [u8; 62] = [
        0x55, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x53, 0x48, 0x81, 0xec, 0x58, 0x01,
        0x00, 0x00, 0x4c, 0x89, 0x4c, 0x24, 0x08, 0x44, 0x89, 0xc5, 0x49, 0x89, 0xcc, 0x49, 0x89,
        0xd6, 0x48, 0x89, 0xf3, 0x49, 0x89, 0xfd, 0x4c, 0x8b, 0xbc, 0x24, 0x90, 0x01, 0x00, 0x00,
        0x49, 0x8b, 0x37, 0x48, 0x8d, 0xbc, 0x24, 0x80, 0x00, 0x00, 0x00, 0xff, 0x15, 0x00, 0x00,
        0x00, 0x00,
    ];

    struct Layout {
        button_opens: usize,
        send_lookup: usize,
    }

    const WHOLE: Layout = Layout {
        button_opens: OPEN_AT,
        send_lookup: LOOKUP_SLOT_AT,
    };

    fn put(buffer: &mut [u8], at: usize, bytes: &[u8]) {
        buffer[at..at + bytes.len()].copy_from_slice(bytes);
    }

    fn relative(from_next: usize, to: usize) -> [u8; 4] {
        (to.wrapping_sub(from_next) as i32).to_le_bytes()
    }

    fn point_slot(memory: &mut [u8], code: usize, call_at: usize, slot: usize) {
        put(
            memory,
            call_at + DISP_AT,
            &relative(code + call_at + SLOT_CALL_LEN, slot),
        );
    }

    fn image_over(memory: &mut [u8], layout: &Layout) -> MainImage {
        let code = memory.as_ptr() as usize;
        let data = code + CODE_LEN;

        put(memory, CLOSURE_AT, &CLOSURE);
        put(memory, OPEN_AT, &OPEN_CODE);
        put(memory, SEND_AT, &SEND_CODE);

        point_slot(
            memory,
            code,
            CLOSURE_AT + CLOSURE.len() - SLOT_CALL_LEN,
            data + BUTTON_SLOT_AT,
        );
        point_slot(
            memory,
            code,
            OPEN_AT + OPEN_LOOKUP_CALL_AT,
            data + LOOKUP_SLOT_AT,
        );
        point_slot(
            memory,
            code,
            SEND_AT + SEND_LOOKUP_CALL_AT,
            data + layout.send_lookup,
        );
        put(
            memory,
            CODE_LEN + BUTTON_SLOT_AT,
            &(code + layout.button_opens).to_le_bytes(),
        );

        let maps = format!(
            "{code:x}-{data:x} r-xp 0 00:00 1  {PATH}\n{data:x}-{end:x} r--p 0 00:00 1  {PATH}\n",
            end = data + CODE_LEN,
        );

        MainImage::from_maps(PathBuf::from(PATH), &maps).unwrap()
    }

    #[test]
    fn the_gif_button_opens_through_the_function_the_send_shares_a_lookup_with() {
        let mut memory = vec![0x90_u8; CODE_LEN * 2];

        let image = image_over(&mut memory, &WHOLE);
        let code = memory.as_ptr() as usize;

        assert_eq!(
            resolve(&image),
            Some(KeepOpenKit {
                open: code + OPEN_AT,
                send: code + SEND_AT,
            })
        );
    }

    #[test]
    fn a_button_opening_elsewhere_is_not_taken() {
        let mut memory = vec![0x90_u8; CODE_LEN * 2];

        let image = image_over(
            &mut memory,
            &Layout {
                button_opens: SEND_AT,
                ..WHOLE
            },
        );

        assert_eq!(resolve(&image), None);
    }

    #[test]
    fn a_send_asking_another_lookup_is_not_taken() {
        let mut memory = vec![0x90_u8; CODE_LEN * 2];

        let image = image_over(
            &mut memory,
            &Layout {
                send_lookup: OTHER_SLOT_AT,
                ..WHOLE
            },
        );

        assert_eq!(resolve(&image), None);
    }

    #[test]
    fn an_anchor_comes_back_as_it_was_kept() {
        let anchor = pack(812.5, -3.25);

        assert_eq!(unpack(anchor), (812.5, -3.25));
    }
}
