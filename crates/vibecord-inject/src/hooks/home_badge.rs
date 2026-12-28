use std::{
    collections::BTreeSet,
    ffi::c_void,
    panic::catch_unwind,
    sync::atomic::{AtomicUsize, Ordering},
};

use vibecord_control::known::fix_discord;

use super::{kits::Kits, plugin_switches};
use crate::{
    hook::{HookError, InlineHook},
    image::{Located, MainImage},
    registry::{Found, Hook},
    scan::Pattern,
};

const BADGES_SOURCE: &[u8] = b"crates/api/src/selectors/badges.rs";
const PROLOGUE: &str = "55 41 56 53 48 83 ec ? 49 89 d6 48 89 fb";
const PROLOGUE_SEARCH: usize = 0x80;
const LEA_LEN: usize = 7;
const SATURATING_SUM: &str = "48 89 df ff 15 ? ? ? ? 01 e8 b9 ff ff ff ff 0f 42 c1";
const NO_COUNT: u32 = 0;

static BADGE_ORIGINAL: AtomicUsize = AtomicUsize::new(0);

type BadgeFn = extern "C" fn(*mut c_void, *mut c_void, *mut c_void) -> u32;

fn sums_after(image: &MainImage, site: usize, sum: &Pattern) -> bool {
    image
        .code(site + LEA_LEN, sum.len())
        .is_some_and(|code| sum.find_from(code, 0) == Some(0))
}

fn badge_start(image: &MainImage, site: usize, prologue: &Pattern, sum: &Pattern) -> Option<usize> {
    if !sums_after(image, site, sum) {
        return None;
    }

    let (from, window) = image.code_before(site, PROLOGUE_SEARCH)?;

    Some(from + prologue.find_all(window).last()?)
}

pub fn home_badge(image: &MainImage) -> Located {
    let (Ok(prologue), Ok(sum)) = (
        PROLOGUE.parse::<Pattern>(),
        SATURATING_SUM.parse::<Pattern>(),
    ) else {
        return Located::NotFound;
    };

    let locations = image.locations_naming(BADGES_SOURCE);

    let found: BTreeSet<usize> = image
        .lea_references(&locations)
        .into_iter()
        .filter_map(|site| badge_start(image, site, &prologue, &sum))
        .collect();

    match found.into_iter().collect::<Vec<_>>()[..] {
        [] => Located::NotFound,
        [start] => Located::At(start),
        _ => Located::Ambiguous,
    }
}

fn hides_pending_count() -> bool {
    catch_unwind(|| {
        plugin_switches::is_switched_on(fix_discord::ID, fix_discord::HIDE_PENDING_COUNT)
    })
    .unwrap_or(false)
}

extern "C" fn badge_detour(cx: *mut c_void, unused: *mut c_void, store: *mut c_void) -> u32 {
    if hides_pending_count() {
        return NO_COUNT;
    }

    let original: BadgeFn =
        unsafe { std::mem::transmute::<usize, BadgeFn>(BADGE_ORIGINAL.load(Ordering::Acquire)) };

    original(cx, unused, store)
}

pub struct HomeBadge;

impl Hook for HomeBadge {
    fn id(&self) -> &'static str {
        "home-badge"
    }

    fn summary(&self) -> &'static str {
        "keeps pending friend requests, message requests and Nitro offers out of the Home \
         button's count (Fix Discord)"
    }

    fn locate(&self, image: &MainImage, _kits: &Kits, _found: &mut Found) -> Located {
        home_badge(image)
    }

    unsafe fn install(
        &self,
        target: *mut u8,
        _kits: &Kits,
        _found: &Found,
    ) -> Result<InlineHook, HookError> {
        let installed = unsafe {
            InlineHook::install_with(target, badge_detour as *const u8, |trampoline| {
                BADGE_ORIGINAL.store(trampoline as usize, Ordering::Release);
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
    const BADGE_AT: usize = 0x400;
    const LEA_OFFSET: usize = 0x3c;
    const PATH_AT: usize = 0x10;
    const LOCATION_AT: usize = 0x100;
    const WORD: usize = size_of::<usize>();
    const PATH: &str = "/opt/phoenix/bin/discord-phoenix";

    const BADGE_HEAD: [u8; 14] = [
        0x55, 0x41, 0x56, 0x53, 0x48, 0x83, 0xec, 0x20, 0x49, 0x89, 0xd6, 0x48, 0x89, 0xfb,
    ];
    const SUM: [u8; 19] = [
        0x48, 0x89, 0xdf, 0xff, 0x15, 0x54, 0xd9, 0x6d, 0x06, 0x01, 0xe8, 0xb9, 0xff, 0xff, 0xff,
        0xff, 0x0f, 0x42, 0xc1,
    ];

    fn put(buffer: &mut [u8], at: usize, bytes: &[u8]) {
        buffer[at..at + bytes.len()].copy_from_slice(bytes);
    }

    fn relative(from_next: usize, to: usize) -> [u8; 4] {
        (to.wrapping_sub(from_next) as i32).to_le_bytes()
    }

    fn image_over(memory: &mut [u8], source: &[u8], sum: &[u8]) -> MainImage {
        let code = memory.as_ptr() as usize;
        let data = code + CODE_LEN;
        let full_path = data + PATH_AT;
        let location = (data + LOCATION_AT).next_multiple_of(WORD);
        let lea_at = BADGE_AT + LEA_OFFSET;

        let lea = code + lea_at;
        let full: Vec<u8> = [
            b"external/+desktop_crates+ld_desktop_src/misc/incubator/libdiscord/".as_slice(),
            source,
        ]
        .concat();

        put(memory, BADGE_AT, &BADGE_HEAD);
        put(memory, lea_at, &[0x48, 0x8d, 0x35]);
        put(memory, lea_at + 3, &relative(lea + LEA_LEN, location));
        put(memory, lea_at + LEA_LEN, sum);
        put(memory, CODE_LEN + PATH_AT, &full);
        put(memory, location - code, &full_path.to_le_bytes());
        put(memory, location - code + WORD, &full.len().to_le_bytes());

        let maps = format!(
            "{code:x}-{data:x} r-xp 0 00:00 1  {PATH}\n{data:x}-{end:x} r--p 0 00:00 1  {PATH}\n",
            end = data + CODE_LEN,
        );

        MainImage::from_maps(PathBuf::from(PATH), &maps).unwrap()
    }

    #[test]
    fn finds_the_badge_summing_two_counts_around_a_badges_location() {
        let mut memory = vec![0x90_u8; CODE_LEN * 2];

        let image = image_over(&mut memory, BADGES_SOURCE, &SUM);
        let code = memory.as_ptr() as usize;

        assert_eq!(home_badge(&image), Located::At(code + BADGE_AT));
    }

    #[test]
    fn a_badges_location_without_the_sum_is_not_the_home_badge() {
        let mut memory = vec![0x90_u8; CODE_LEN * 2];
        let mut other = SUM;

        other[10] = 0xd8;

        let image = image_over(&mut memory, BADGES_SOURCE, &other);

        assert_eq!(home_badge(&image), Located::NotFound);
    }

    #[test]
    fn the_sum_beside_another_source_is_not_the_home_badge() {
        let mut memory = vec![0x90_u8; CODE_LEN * 2];

        let image = image_over(&mut memory, b"crates/api/src/selectors/unread.rs", &SUM);

        assert_eq!(home_badge(&image), Located::NotFound);
    }
}
