use std::sync::{
    OnceLock,
    atomic::{AtomicUsize, Ordering},
};

use iced_x86::{Decoder, DecoderOptions, Mnemonic, OpKind};

use super::settings_page::{borrowed_page, settings_pages};
use crate::{
    hook::{HookError, InlineHook},
    image::{Located, MainImage},
    registry::Hook,
    scan::{FindResult, Pattern},
};

const ICON_LOOKUP: &str = "40 0f b6 c7 48 8d 0d ? ? ? ? 0f b7 04 41 c3";
const ICON_LOOKUP_LEN: usize = 16;
const AFTER_TITLE_CALL: usize = 0x60;
const ICON_NAMES_START: &[u8] = b"A Accessibility Achievements ";
const ICON_NAMES_WINDOW: usize = 0x8000;
pub const VIBECORD_ICON: &str = "PuzzlePiece";

static ICON: OnceLock<u16> = OnceLock::new();
static ICON_ORIGINAL: AtomicUsize = AtomicUsize::new(0);

pub fn icon_index(names: &[u8], wanted: &str) -> Option<u16> {
    let index = names
        .split(|byte| *byte == b' ')
        .take_while(|name| name.iter().all(u8::is_ascii_alphanumeric))
        .position(|name| name == wanted.as_bytes())?;

    u16::try_from(index).ok()
}

fn icon_names(image: &MainImage) -> Option<&'static [u8]> {
    let [start] = image.find_data(ICON_NAMES_START)[..] else {
        return None;
    };

    (ICON_NAMES_START.len()..=ICON_NAMES_WINDOW)
        .rev()
        .step_by(0x100)
        .find_map(|len| image.readable(start, len))
}

fn is_icon_lookup(image: &MainImage, pattern: &Pattern, address: usize) -> bool {
    image
        .code(address, ICON_LOOKUP_LEN)
        .is_some_and(|code| pattern.find_unique(code) == FindResult::Unique(0))
}

fn direct_calls_after(image: &MainImage, site: usize) -> Vec<usize> {
    let Some(code) = image.code(site, AFTER_TITLE_CALL) else {
        return Vec::new();
    };

    Decoder::with_ip(64, code, site as u64, DecoderOptions::NONE)
        .into_iter()
        .take_while(|instruction| !instruction.is_invalid())
        .filter(|instruction| {
            instruction.mnemonic() == Mnemonic::Call
                && instruction.op0_kind() == OpKind::NearBranch64
        })
        .map(|instruction| instruction.near_branch64() as usize)
        .collect()
}

fn icon_lookup(image: &MainImage, title: usize) -> Option<usize> {
    let pattern: Pattern = ICON_LOOKUP.parse().ok()?;

    let slots = image.find_data(&(title as u64).to_le_bytes());
    let mut found: Vec<usize> = image
        .call_references(&slots)
        .into_iter()
        .flat_map(|site| direct_calls_after(image, site))
        .filter(|target| is_icon_lookup(image, &pattern, *target))
        .collect();

    found.sort_unstable();
    found.dedup();

    match found[..] {
        [lookup] => Some(lookup),
        _ => None,
    }
}

type IconFn = extern "C" fn(u8) -> u32;

extern "C" fn icon_detour(page: u8) -> u32 {
    if borrowed_page() == Some(page)
        && let Some(icon) = ICON.get()
    {
        return u32::from(*icon);
    }

    let original: IconFn =
        unsafe { std::mem::transmute::<usize, IconFn>(ICON_ORIGINAL.load(Ordering::Acquire)) };

    original(page)
}

pub struct SettingsIcon;

impl Hook for SettingsIcon {
    fn id(&self) -> &'static str {
        "settings-icon"
    }

    fn summary(&self) -> &'static str {
        "gives the vibecord row in the settings sidebar a puzzle-piece icon"
    }

    fn locate(&self, image: &MainImage) -> Located {
        let Some(pages) = settings_pages(image) else {
            return Located::NotFound;
        };
        let Some(icon) = icon_names(image).and_then(|names| icon_index(names, VIBECORD_ICON))
        else {
            return Located::NotFound;
        };

        let _ = ICON.set(icon);

        icon_lookup(image, pages.title).map_or(Located::NotFound, Located::At)
    }

    unsafe fn install(&self, target: *mut u8) -> Result<InlineHook, HookError> {
        unsafe {
            InlineHook::install_with(target, icon_detour as *const u8, |trampoline| {
                ICON_ORIGINAL.store(trampoline as usize, Ordering::Release);
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn icon_index_counts_names_before_the_wanted_one() {
        let names = b"A Accessibility Achievements Fire PuzzlePiece Trophy trailing::text";

        assert_eq!(icon_index(names, "A"), Some(0));
        assert_eq!(icon_index(names, "PuzzlePiece"), Some(4));
        assert_eq!(icon_index(names, "Puzzle"), None);
    }

    #[test]
    fn icon_index_stops_where_the_name_list_ends() {
        let names = b"A Accessibility glued::path PuzzlePiece";

        assert_eq!(icon_index(names, "PuzzlePiece"), None);
    }
}
