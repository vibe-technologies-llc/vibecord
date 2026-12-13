use std::sync::{
    OnceLock,
    atomic::{AtomicUsize, Ordering},
};

use iced_x86::{Decoder, DecoderOptions, Mnemonic, OpKind};

use super::{
    page_model::Role,
    settings_page::{role_of, settings_pages},
};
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
const ROLES: [Role; 4] = [Role::Combined, Role::Plugins, Role::Themes, Role::About];
const BADGE_PATH: &[u8] = b"web/poggermode/poggermode_settings_badge.svg";
const BADGE_LOOKUP: &str = "31 c0 40 80 ff ? 48 8d 0d ? ? ? ? 48 0f 44 c1 6a ? 5a c3";
const BADGE_LEA_AT: usize = 6;

static ICONS: OnceLock<[Option<u16>; 4]> = OnceLock::new();
static ICON_ORIGINAL: AtomicUsize = AtomicUsize::new(0);
static BADGE_ORIGINAL: AtomicUsize = AtomicUsize::new(0);

#[repr(C)]
struct Badge {
    path: *const u8,
    len: usize,
}

type BadgeFn = extern "C" fn(u8) -> Badge;

pub fn icon_index(names: &[u8], wanted: &str) -> Option<u16> {
    let index = names
        .split(|byte| *byte == b' ')
        .take_while(|name| name.iter().all(u8::is_ascii_alphanumeric))
        .position(|name| name == wanted.as_bytes())?;

    u16::try_from(index).ok()
}

pub fn icon_names(image: &MainImage) -> Option<&'static [u8]> {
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

    let slots = image.words_within(title..title + 1);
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

fn role_icon(role: Role) -> Option<u16> {
    let index = ROLES.iter().position(|known| *known == role)?;

    ICONS.get()?[index]
}

extern "C" fn icon_detour(page: u8) -> u32 {
    if let Some(icon) = role_of(page).and_then(role_icon) {
        return u32::from(icon);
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
        "gives vibecord's rows in the settings sidebar their icons (puzzle piece, palette, info)"
    }

    fn locate(&self, image: &MainImage) -> Located {
        let Some(pages) = settings_pages(image) else {
            return Located::NotFound;
        };
        let Some(names) = icon_names(image) else {
            return Located::NotFound;
        };

        let icons = ROLES.map(|role| icon_index(names, role.icon()));

        if icons[0].is_none() {
            return Located::NotFound;
        }

        let _ = ICONS.set(icons);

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

pub fn badge_lookup(image: &MainImage) -> Option<usize> {
    let pattern: Pattern = BADGE_LOOKUP.parse().ok()?;

    let starts: Vec<usize> = image
        .lea_references(&image.find_data(BADGE_PATH))
        .into_iter()
        .filter_map(|lea| lea.checked_sub(BADGE_LEA_AT))
        .filter(|start| {
            image
                .code(*start, pattern.len())
                .is_some_and(|code| pattern.find_all(code) == [0])
        })
        .collect();

    match starts[..] {
        [start] => Some(start),
        _ => None,
    }
}

fn badge_call(image: &MainImage) -> Option<usize> {
    let lookup = badge_lookup(image)?;
    let slots = image.words_within(lookup..lookup + 1);

    let [call] = image.call_references(&slots)[..] else {
        return None;
    };

    Some(call)
}

extern "C" fn badge_detour(page: u8) -> Badge {
    if role_of(page).is_some() {
        return Badge {
            path: std::ptr::null(),
            len: 0,
        };
    }

    let original: BadgeFn =
        unsafe { std::mem::transmute::<usize, BadgeFn>(BADGE_ORIGINAL.load(Ordering::Acquire)) };

    original(page)
}

pub struct SettingsBadge;

impl Hook for SettingsBadge {
    fn id(&self) -> &'static str {
        "settings-badge"
    }

    fn summary(&self) -> &'static str {
        "keeps Party Mode's confetti badge off the vibecord row that borrows its page"
    }

    fn locate(&self, image: &MainImage) -> Located {
        let Some(call) = badge_call(image) else {
            return Located::NotFound;
        };
        let Some(lookup) = badge_lookup(image) else {
            return Located::NotFound;
        };

        BADGE_ORIGINAL.store(lookup, Ordering::Release);

        Located::At(call)
    }

    unsafe fn install(&self, target: *mut u8) -> Result<InlineHook, HookError> {
        unsafe { InlineHook::redirect_call(target, badge_detour as *const u8) }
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

    #[test]
    fn the_badge_lookup_answers_party_mode_s_page_only() {
        let code: Vec<u8> = "31 c0 40 80 ff 0d 48 8d 0d 19 f5 02 f0 48 0f 44 c1 6a 2c 5a c3"
            .split_whitespace()
            .map(|byte| u8::from_str_radix(byte, 16).unwrap())
            .collect();

        assert_eq!(
            BADGE_LOOKUP.parse::<Pattern>().unwrap().find_all(&code),
            [0]
        );
        assert_eq!(&code[BADGE_LEA_AT..BADGE_LEA_AT + 3], [0x48, 0x8d, 0x0d]);
    }
}
