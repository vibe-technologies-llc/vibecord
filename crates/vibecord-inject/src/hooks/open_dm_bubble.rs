use std::{
    collections::BTreeSet,
    ffi::c_void,
    ops::RangeInclusive,
    panic::catch_unwind,
    sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
};

use super::{download_trust::locations_naming, plugin_switches};
use crate::{
    hook::{HookError, InlineHook},
    image::{Located, MainImage},
    registry::Hook,
    scan::Pattern,
};

const PLACE_SOURCE: &[u8] = b"discord-desktop-shared/src/open_place.rs";
const APPLY_PROLOGUE: &str = "55 41 57 41 56 41 55 41 54 53 48 81 ec ? ? 00 00 48 89 d3 49 89 f7 \
     49 89 fc 8b 0e 83 c1 fd";
const APPLY_REACH: usize = 0x200;
const DMS_SOURCE: &[u8] = b"discord-desktop-guild-rail/src/rail/dms.rs";
const FILTER_CALL: &str = "e8 ? ? ? ? 84 c0 74";
const FILTER_CALL_REACH: usize = 0x80;
const FILTER_SHAPE: &str = "41 56 53 48 83 ec ? 48 89 e3 48 89 33 48 8b 37 48 8d 15 ? ? ? ? 4c \
     8d 74 24 ? 4c 89 f7 ff 15 ? ? ? ? bf ? ? 00 00 49 03 3e 48 89 de ff 15";
const CALL_OPCODE: u8 = 0xe8;
const CALL_LEN: usize = 5;
const GUILDLESS_PLACES: RangeInclusive<u64> = 2..=4;
const FIX_DISCORD: &str = "fix-discord";
const HIDE_OPEN_DM_BUBBLE: &str = "hide_open_dm_bubble";

static APPLY_ORIGINAL: AtomicUsize = AtomicUsize::new(0);
static FILTER_ORIGINAL: AtomicUsize = AtomicUsize::new(0);
static PLACE_TRACKED: AtomicBool = AtomicBool::new(false);
static OPEN_PRIVATE_CHANNEL: AtomicU64 = AtomicU64::new(0);

type ApplyFn = extern "C" fn(*mut c_void, *const u64, *mut c_void) -> usize;
type FilterFn = extern "C" fn(*const c_void, u64) -> bool;

fn call_target(image: &MainImage, call: usize) -> Option<usize> {
    let displacement = image.code(call + 1, 4)?;
    let displacement = i32::from_le_bytes(displacement.try_into().ok()?);

    Some((call + CALL_LEN).wrapping_add_signed(displacement as isize))
}

fn has_shape(image: &MainImage, start: usize, shape: &Pattern) -> bool {
    image
        .code(start, shape.len())
        .is_some_and(|code| shape.find_from(code, 0) == Some(0))
}

fn only(found: BTreeSet<usize>) -> Located {
    match found.into_iter().collect::<Vec<_>>()[..] {
        [] => Located::NotFound,
        [target] => Located::At(target),
        _ => Located::Ambiguous,
    }
}

fn applies_called_after(image: &MainImage, site: usize, prologue: &Pattern) -> Vec<usize> {
    let Some(code) = image.code(site, APPLY_REACH) else {
        return Vec::new();
    };

    code.iter()
        .enumerate()
        .filter(|&(_, &byte)| byte == CALL_OPCODE)
        .filter_map(|(offset, _)| call_target(image, site + offset))
        .filter(|&target| has_shape(image, target, prologue))
        .collect()
}

pub fn place_apply(image: &MainImage) -> Located {
    let Ok(prologue) = APPLY_PROLOGUE.parse::<Pattern>() else {
        return Located::NotFound;
    };

    let locations = locations_naming(image, PLACE_SOURCE);

    only(
        image
            .lea_references(&locations)
            .into_iter()
            .flat_map(|site| applies_called_after(image, site, &prologue))
            .collect(),
    )
}

fn filter_called_before(
    image: &MainImage,
    site: usize,
    call: &Pattern,
    shape: &Pattern,
) -> Option<usize> {
    let (from, window) = image.code_before(site, FILTER_CALL_REACH)?;
    let offset = *call.find_all(window).last()?;

    call_target(image, from + offset).filter(|&target| has_shape(image, target, shape))
}

pub fn rail_dm_filter(image: &MainImage) -> Located {
    let (Ok(call), Ok(shape)) = (
        FILTER_CALL.parse::<Pattern>(),
        FILTER_SHAPE.parse::<Pattern>(),
    ) else {
        return Located::NotFound;
    };

    let locations = locations_naming(image, DMS_SOURCE);

    only(
        image
            .lea_references(&locations)
            .into_iter()
            .filter_map(|site| filter_called_before(image, site, &call, &shape))
            .collect(),
    )
}

fn private_channel_of(tag: u64, first_field: u64) -> u64 {
    if GUILDLESS_PLACES.contains(&tag) {
        first_field
    } else {
        0
    }
}

fn hidden(open: u64, channel: u64) -> bool {
    open != 0 && open == channel
}

fn remember_place(place: *const u64) {
    if place.is_null() {
        return;
    }

    let (tag, first_field) = unsafe { (place.read(), place.add(1).read()) };

    OPEN_PRIVATE_CHANNEL.store(private_channel_of(tag, first_field), Ordering::Relaxed);
}

fn hides_open_dm_bubble() -> bool {
    catch_unwind(|| plugin_switches::is_switched_on(FIX_DISCORD, HIDE_OPEN_DM_BUBBLE))
        .unwrap_or(false)
}

extern "C" fn apply_detour(model: *mut c_void, place: *const u64, cx: *mut c_void) -> usize {
    remember_place(place);

    let original: ApplyFn =
        unsafe { std::mem::transmute::<usize, ApplyFn>(APPLY_ORIGINAL.load(Ordering::Acquire)) };

    original(model, place, cx)
}

extern "C" fn filter_detour(store: *const c_void, channel: u64) -> bool {
    if hidden(OPEN_PRIVATE_CHANNEL.load(Ordering::Relaxed), channel) && hides_open_dm_bubble() {
        return false;
    }

    let original: FilterFn =
        unsafe { std::mem::transmute::<usize, FilterFn>(FILTER_ORIGINAL.load(Ordering::Acquire)) };

    original(store, channel)
}

pub struct OpenPlace;

impl Hook for OpenPlace {
    fn id(&self) -> &'static str {
        "open-place"
    }

    fn summary(&self) -> &'static str {
        "remembers the channel open in Phoenix, so the rail can leave out its DM bubble (Fix \
         Discord)"
    }

    fn locate(&self, image: &MainImage) -> Located {
        place_apply(image)
    }

    unsafe fn install(&self, target: *mut u8) -> Result<InlineHook, HookError> {
        let installed = unsafe {
            InlineHook::install_with(target, apply_detour as *const u8, |trampoline| {
                APPLY_ORIGINAL.store(trampoline as usize, Ordering::Release);
            })
        }?;

        PLACE_TRACKED.store(true, Ordering::Release);

        Ok(installed)
    }
}

pub struct RailDmBubble;

impl Hook for RailDmBubble {
    fn id(&self) -> &'static str {
        "rail-dm-bubble"
    }

    fn summary(&self) -> &'static str {
        "leaves the open DM out of the server rail's unread DM bubbles (Fix Discord)"
    }

    fn locate(&self, image: &MainImage) -> Located {
        rail_dm_filter(image)
    }

    unsafe fn install(&self, target: *mut u8) -> Result<InlineHook, HookError> {
        if !PLACE_TRACKED.load(Ordering::Acquire) {
            return Err(HookError::Unresolved { ip: target as u64 });
        }

        let installed = unsafe {
            InlineHook::install_with(target, filter_detour as *const u8, |trampoline| {
                FILTER_ORIGINAL.store(trampoline as usize, Ordering::Release);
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

    const CODE_LEN: usize = 0x800;
    const TARGET_AT: usize = 0x100;
    const CALL_AT: usize = 0x3c0;
    const LEA_AT: usize = 0x400;
    const PATH_AT: usize = 0x10;
    const LOCATION_AT: usize = 0x100;
    const WORD: usize = size_of::<usize>();
    const PATH: &str = "/opt/phoenix/bin/discord-phoenix";

    const APPLY: [u8; 31] = [
        0x55, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x53, 0x48, 0x81, 0xec, 0x88, 0x00,
        0x00, 0x00, 0x48, 0x89, 0xd3, 0x49, 0x89, 0xf7, 0x49, 0x89, 0xfc, 0x8b, 0x0e, 0x83, 0xc1,
        0xfd,
    ];
    const FILTER: [u8; 52] = [
        0x41, 0x56, 0x53, 0x48, 0x83, 0xec, 0x28, 0x48, 0x89, 0xe3, 0x48, 0x89, 0x33, 0x48, 0x8b,
        0x37, 0x48, 0x8d, 0x15, 0x13, 0xc3, 0x9a, 0x0b, 0x4c, 0x8d, 0x74, 0x24, 0x08, 0x4c, 0x89,
        0xf7, 0xff, 0x15, 0x4d, 0xf5, 0x22, 0x0c, 0xbf, 0x60, 0x3c, 0x00, 0x00, 0x49, 0x03, 0x3e,
        0x48, 0x89, 0xde, 0xff, 0x15, 0xb4, 0x96,
    ];

    struct Layout<'a> {
        source: &'a [u8],
        target: &'a [u8],
        call_at: usize,
        after_call: &'a [u8],
    }

    fn put(buffer: &mut [u8], at: usize, bytes: &[u8]) {
        buffer[at..at + bytes.len()].copy_from_slice(bytes);
    }

    fn relative(from_next: usize, to: usize) -> [u8; 4] {
        (to.wrapping_sub(from_next) as i32).to_le_bytes()
    }

    fn image_over(memory: &mut [u8], layout: &Layout<'_>) -> MainImage {
        let code = memory.as_ptr() as usize;
        let data = code + CODE_LEN;
        let full_path = data + PATH_AT;
        let location = (data + LOCATION_AT).next_multiple_of(WORD);
        let lea = code + LEA_AT;
        let call = code + layout.call_at;
        let full: Vec<u8> = [b"external/libdiscord/desktop/".as_slice(), layout.source].concat();

        put(memory, TARGET_AT, layout.target);
        put(memory, layout.call_at, &[CALL_OPCODE]);
        put(
            memory,
            layout.call_at + 1,
            &relative(call + CALL_LEN, code + TARGET_AT),
        );
        put(memory, layout.call_at + CALL_LEN, layout.after_call);
        put(memory, LEA_AT, &[0x48, 0x8d, 0x0d]);
        put(memory, LEA_AT + 3, &relative(lea + 7, location));
        put(memory, CODE_LEN + PATH_AT, &full);
        put(memory, location - code, &full_path.to_le_bytes());
        put(memory, location - code + WORD, &full.len().to_le_bytes());

        let maps = format!(
            "{code:x}-{data:x} r-xp 0 00:00 1  {PATH}\n{data:x}-{end:x} r--p 0 00:00 1  {PATH}\n",
            end = data + CODE_LEN,
        );

        MainImage::from_maps(PathBuf::from(PATH), &maps).unwrap()
    }

    fn filter_layout(target: &[u8]) -> Layout<'_> {
        Layout {
            source: DMS_SOURCE,
            target,
            call_at: CALL_AT,
            after_call: &[0x84, 0xc0, 0x74, 0x97],
        }
    }

    #[test]
    fn finds_the_rail_filter_called_before_the_dms_location() {
        let mut memory = vec![0x90_u8; CODE_LEN * 2];

        let image = image_over(&mut memory, &filter_layout(&FILTER));
        let code = memory.as_ptr() as usize;

        assert_eq!(rail_dm_filter(&image), Located::At(code + TARGET_AT));
    }

    #[test]
    fn a_callee_of_another_shape_is_not_the_filter() {
        let mut memory = vec![0x90_u8; CODE_LEN * 2];
        let mut other = FILTER;

        other[42] = 0x4d;

        let image = image_over(&mut memory, &filter_layout(&other));

        assert_eq!(rail_dm_filter(&image), Located::NotFound);
    }

    #[test]
    fn finds_the_place_apply_called_after_an_open_place_location() {
        let mut memory = vec![0x90_u8; CODE_LEN * 2];

        let image = image_over(
            &mut memory,
            &Layout {
                source: PLACE_SOURCE,
                target: &APPLY,
                call_at: LEA_AT + 0x40,
                after_call: &[],
            },
        );
        let code = memory.as_ptr() as usize;

        assert_eq!(place_apply(&image), Located::At(code + TARGET_AT));
    }

    #[test]
    fn a_call_before_the_open_place_location_is_not_the_apply() {
        let mut memory = vec![0x90_u8; CODE_LEN * 2];

        let image = image_over(
            &mut memory,
            &Layout {
                source: PLACE_SOURCE,
                target: &APPLY,
                call_at: CALL_AT,
                after_call: &[],
            },
        );

        assert_eq!(place_apply(&image), Located::NotFound);
    }

    #[test]
    fn only_the_private_channel_open_is_hidden() {
        let open = 1_100_000_000_000_000_001;
        let other = 1_100_000_000_000_000_002;
        let guild = 1_100_000_000_000_000_003;

        assert!(hidden(private_channel_of(4, open), open));
        assert!(!hidden(private_channel_of(4, open), other));
        assert!(!hidden(private_channel_of(6, guild), guild));
        assert!(!hidden(private_channel_of(0, 0), 0));
    }
}
