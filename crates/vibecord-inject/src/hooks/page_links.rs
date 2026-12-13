use std::{
    ffi::c_void,
    panic::{AssertUnwindSafe, catch_unwind},
    sync::atomic::{AtomicUsize, Ordering},
};

use iced_x86::{Decoder, DecoderOptions, Mnemonic};

use super::settings_view;
use crate::{
    hook::{HookError, InlineHook},
    image::{Located, MainImage},
    registry::Hook,
    scan::Pattern,
};

const URL_SOURCE: &[u8] = b"mana-foundation/src/external_url.rs";
const LOCATION_REACH: usize = 0x100;
const SPAWN_CALL_WITHIN: usize = 0x20;
const OPENER_PROLOGUE: &str = "55 41 57 41 56 41 55 41 54 53 48 81 ec";
const PROLOGUE_SEARCH: usize = 0x200;
const MIN_CALLERS: usize = 3;
const WINDOW_REFRESH: &str = "48 89 f8 48 8b bf ? ? ? ? 48 b9 ff ff ff ff ff ff ff 7f 48 39 4f 10 \
     73 ? 0f b6 4f ? 80 c1 fd 80 f9 fd 77 ? c6 80 ? ? ? ? 01 be 01 00 00 00 e9";
const REFUSED_LINK: &str = "";

static OPEN_URL_ORIGINAL: AtomicUsize = AtomicUsize::new(0);
static OPENER: AtomicUsize = AtomicUsize::new(0);

type OpenUrl = extern "C" fn(*mut u8, *const c_void, *const u8, usize) -> *mut u8;

fn calls_a_slot_soon(image: &MainImage, site: usize) -> bool {
    let Some(code) = image.code(site, SPAWN_CALL_WITHIN) else {
        return false;
    };

    Decoder::with_ip(64, code, site as u64, DecoderOptions::NONE)
        .into_iter()
        .take_while(|instruction| !instruction.is_invalid())
        .any(|instruction| {
            instruction.mnemonic() == Mnemonic::Call && instruction.is_ip_rel_memory_operand()
        })
}

fn function_start(image: &MainImage, site: usize, prologue: &Pattern) -> Option<usize> {
    let (from, window) = image.code_before(site, PROLOGUE_SEARCH)?;

    prologue.find_all(window).last().map(|offset| from + offset)
}

pub fn pick_opener(candidates: &[(usize, usize)]) -> Located {
    let mut ranked: Vec<(usize, usize)> = candidates
        .iter()
        .copied()
        .filter(|(_, callers)| *callers >= MIN_CALLERS)
        .collect();

    ranked.sort_by_key(|(start, callers)| (std::cmp::Reverse(*callers), *start));
    ranked.dedup();

    match ranked[..] {
        [] => Located::NotFound,
        [(start, _)] => Located::At(start),
        [(start, most), (_, next), ..] if most > next => Located::At(start),
        _ => Located::Ambiguous,
    }
}

pub fn url_opener(image: &MainImage) -> Located {
    let Ok(prologue) = OPENER_PROLOGUE.parse::<Pattern>() else {
        return Located::NotFound;
    };

    let locations: Vec<usize> = image
        .find_data(URL_SOURCE)
        .into_iter()
        .flat_map(|source| image.words_within(source.saturating_sub(LOCATION_REACH)..source + 1))
        .collect();

    let mut starts: Vec<usize> = image
        .lea_references(&locations)
        .into_iter()
        .filter(|site| calls_a_slot_soon(image, *site))
        .filter_map(|site| function_start(image, site, &prologue))
        .collect();

    starts.sort_unstable();
    starts.dedup();

    let candidates: Vec<(usize, usize)> = starts
        .into_iter()
        .map(|start| {
            let slots = image.words_within(start..start + 1);

            (start, image.call_references(&slots).len())
        })
        .collect();

    pick_opener(&candidates)
}

pub fn located_opener() -> Option<usize> {
    Some(OPENER.load(Ordering::Acquire)).filter(|start| *start != 0)
}

pub fn window_refresh(image: &MainImage) -> Located {
    WINDOW_REFRESH
        .parse::<Pattern>()
        .map_or(Located::NotFound, |pattern| image.locate(&pattern))
}

fn page_link(url: *const u8, len: usize) -> bool {
    let bytes = unsafe { std::slice::from_raw_parts(url, len) };

    std::str::from_utf8(bytes).is_ok_and(settings_view::follow)
}

extern "C" fn open_url_detour(
    out: *mut u8,
    app: *const c_void,
    url: *const u8,
    len: usize,
) -> *mut u8 {
    let original: OpenUrl =
        unsafe { std::mem::transmute::<usize, OpenUrl>(OPEN_URL_ORIGINAL.load(Ordering::Acquire)) };

    if catch_unwind(AssertUnwindSafe(|| page_link(url, len))).unwrap_or(false) {
        let _ = catch_unwind(settings_view::redraw);

        return original(out, app, REFUSED_LINK.as_ptr(), REFUSED_LINK.len());
    }

    original(out, app, url, len)
}

pub struct PageLinks;

impl Hook for PageLinks {
    fn id(&self) -> &'static str {
        "page-links"
    }

    fn summary(&self) -> &'static str {
        "follows the vibecord page's own links on the main thread and redraws the page"
    }

    fn locate(&self, image: &MainImage) -> Located {
        let refresh = match window_refresh(image) {
            Located::At(refresh) => refresh,
            other => return other,
        };

        settings_view::install_refresh(refresh);

        let opener = url_opener(image);

        if let Located::At(start) = opener {
            OPENER.store(start, Ordering::Release);
        }

        opener
    }

    unsafe fn install(&self, target: *mut u8) -> Result<InlineHook, HookError> {
        let installed = unsafe {
            InlineHook::install_with(target, open_url_detour as *const u8, |trampoline| {
                OPEN_URL_ORIGINAL.store(trampoline as usize, Ordering::Release);
            })
        }?;

        settings_view::enable_links();

        Ok(installed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_opener_is_the_external_url_function_with_the_most_callers() {
        assert_eq!(
            pick_opener(&[(0x100, 1), (0x200, 9), (0x300, 4)]),
            Located::At(0x200)
        );
        assert_eq!(pick_opener(&[(0x200, 9), (0x300, 9)]), Located::Ambiguous);
        assert_eq!(pick_opener(&[(0x100, 2)]), Located::NotFound);
        assert_eq!(pick_opener(&[]), Located::NotFound);
    }
}
