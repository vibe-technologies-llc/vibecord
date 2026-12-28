use std::sync::atomic::{AtomicUsize, Ordering};

use iced_x86::{Instruction, Mnemonic};
use parking_lot::Mutex;

use super::{
    asm::{decode_at, direct_call_target},
    kits::{KitId, Kits},
    page_model::Role,
    settings_page::role_of,
};
use crate::{
    hook::{HookError, InlineHook},
    image::{Located, MainImage},
    parts::Part,
    registry::{Found, Hook, Need},
    scan::Pattern,
};

const ICON_LOOKUP_LEN: usize = 16;
const ICON_BYTES: usize = size_of::<u16>();
const TABLE_PAGES: usize = 32;
const AFTER_TITLE_CALL: usize = 0x60;
const ICON_NAMES_START: &[u8] = b"A Accessibility Achievements ";
const ICON_NAMES_WINDOW: usize = 0x8000;
const ROLES: [Role; 4] = [Role::Combined, Role::Plugins, Role::Themes, Role::About];
const BADGE_PATH: &[u8] = b"web/poggermode/poggermode_settings_badge.svg";
const BADGE_LOOKUP: &str = "31 c0 40 80 ff ? 48 8d 0d ? ? ? ? 48 0f 44 c1";
const BADGE_LEA_AT: usize = 6;

type RoleIcons = [Option<u16>; ROLES.len()];

struct IconTable {
    entries: *mut u16,
    phoenix: Vec<u16>,
    icons: RoleIcons,
}

unsafe impl Send for IconTable {}

static TABLE: Mutex<Option<IconTable>> = Mutex::new(None);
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

fn indexed_table(code: &[Instruction]) -> Option<usize> {
    code.windows(2).find_map(|pair| {
        let [lea, load] = pair else {
            return None;
        };

        let shaped = lea.mnemonic() == Mnemonic::Lea
            && lea.is_ip_rel_memory_operand()
            && load.mnemonic() == Mnemonic::Movzx
            && load.memory_size().size() == ICON_BYTES
            && load.memory_base() == lea.op0_register()
            && load.memory_index_scale() as usize == ICON_BYTES
            && load.memory_displacement64() == 0;

        shaped.then(|| lea.ip_rel_memory_address() as usize)
    })
}

fn table_read_after(image: &MainImage, title_call: usize) -> Option<usize> {
    let after = decode_at(image, title_call, AFTER_TITLE_CALL);

    indexed_table(&after).or_else(|| {
        after
            .iter()
            .filter_map(direct_call_target)
            .find_map(|lookup| indexed_table(&decode_at(image, lookup, ICON_LOOKUP_LEN)))
    })
}

fn holds_icons(image: &MainImage, table: usize, names: usize) -> bool {
    image
        .readable(table, TABLE_PAGES * ICON_BYTES)
        .is_some_and(|table| {
            table
                .as_chunks::<ICON_BYTES>()
                .0
                .iter()
                .take(TABLE_PAGES - 1)
                .all(|icon| usize::from(u16::from_le_bytes(*icon)) < names)
        })
}

fn icon_count(names: &[u8]) -> usize {
    names
        .split(|byte| *byte == b' ')
        .take_while(|name| name.iter().all(u8::is_ascii_alphanumeric))
        .count()
}

fn icon_table(image: &MainImage, title: usize, names: &[u8]) -> Option<usize> {
    let slots = image.words_within(title..title + 1);
    let count = icon_count(names);

    let mut found: Vec<usize> = image
        .call_references(&slots)
        .into_iter()
        .filter_map(|site| table_read_after(image, site))
        .filter(|table| holds_icons(image, *table, count))
        .collect();

    found.sort_unstable();
    found.dedup();

    match found[..] {
        [table] => Some(table),
        _ => None,
    }
}

pub fn icons_shown(
    phoenix: &[u16],
    icons: &RoleIcons,
    role_of: impl Fn(u8) -> Option<Role>,
) -> Vec<u16> {
    (0_u8..)
        .zip(phoenix)
        .map(|(page, phoenix)| {
            role_of(page)
                .and_then(|role| ROLES.iter().position(|known| *known == role))
                .and_then(|index| icons[index])
                .unwrap_or(*phoenix)
        })
        .collect()
}

pub fn show_icons() {
    let table = TABLE.lock();

    let Some(table) = table.as_ref() else {
        return;
    };

    for (page, icon) in icons_shown(&table.phoenix, &table.icons, role_of)
        .into_iter()
        .enumerate()
    {
        unsafe { table.entries.add(page).write_volatile(icon) };
    }
}

pub struct SettingsIcon;

impl Hook for SettingsIcon {
    fn id(&self) -> &'static str {
        "settings-icon"
    }

    fn summary(&self) -> &'static str {
        "gives vibecord's rows in the settings sidebar their icons (puzzle piece, palette, info)"
    }

    fn requires(&self) -> &'static [Need] {
        &[Need::Kit(KitId::SettingsPages)]
    }

    fn locate(&self, image: &MainImage, kits: &Kits, found: &mut Found) -> Located {
        let table = kits
            .settings_pages
            .zip(icon_names(image).part("the icon names"))
            .and_then(|(pages, names)| {
                found.keep::<RoleIcons>(ROLES.map(|role| icon_index(names, role.icon())));

                icon_table(image, pages.title, names).part("the pages' icon table")
            });

        table.map_or(Located::NotFound, Located::At)
    }

    unsafe fn install(
        &self,
        target: *mut u8,
        _kits: &Kits,
        found: &Found,
    ) -> Result<InlineHook, HookError> {
        let icons = *found
            .get::<RoleIcons>()
            .ok_or(HookError::Unresolved { ip: target as u64 })?;

        let installed = unsafe { InlineHook::keep_data(target, TABLE_PAGES * ICON_BYTES) }?;
        let entries = target.cast::<u16>();

        *TABLE.lock() = Some(IconTable {
            entries,
            phoenix: (0..TABLE_PAGES)
                .map(|page| unsafe { entries.add(page).read_volatile() })
                .collect(),
            icons,
        });
        show_icons();

        Ok(installed)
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

    fn locate(&self, image: &MainImage, _kits: &Kits, found: &mut Found) -> Located {
        let Some(call) = badge_call(image) else {
            return Located::NotFound;
        };
        let Some(lookup) = badge_lookup(image) else {
            return Located::NotFound;
        };

        found.keep(lookup);

        Located::At(call)
    }

    unsafe fn install(
        &self,
        target: *mut u8,
        _kits: &Kits,
        found: &Found,
    ) -> Result<InlineHook, HookError> {
        let Some(&lookup) = found.get::<usize>() else {
            return Err(HookError::Unresolved { ip: target as u64 });
        };

        BADGE_ORIGINAL.store(lookup, Ordering::Release);

        unsafe { InlineHook::redirect_call(target, badge_detour as *const u8) }
    }
}

#[cfg(test)]
mod tests {
    use iced_x86::{Decoder, DecoderOptions};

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

    fn decoded(code: &str) -> Vec<Instruction> {
        let code: Vec<u8> = code
            .split_whitespace()
            .map(|byte| u8::from_str_radix(byte, 16).unwrap())
            .collect();

        Decoder::with_ip(64, &code, 0x1000, DecoderOptions::NONE)
            .into_iter()
            .collect()
    }

    #[test]
    fn the_icon_table_is_the_one_read_two_bytes_at_a_time_by_page() {
        let words = decoded("48 8d 0d f9 0f 00 00 0f b7 04 41 c3");
        let bytes = decoded("48 8d 0d f9 0f 00 00 0f b6 04 01 c3");
        let another_base = decoded("48 8d 0d f9 0f 00 00 0f b7 04 42 c3");

        assert_eq!(indexed_table(&words), Some(0x2000));
        assert_eq!(indexed_table(&bytes), None);
        assert_eq!(indexed_table(&another_base), None);
    }

    #[test]
    fn only_the_pages_vibecord_borrows_change_their_icon() {
        let icons = [Some(70), Some(71), None, Some(73)];
        let role_of = |page| match page {
            1 => Some(Role::Plugins),
            2 => Some(Role::Themes),
            _ => None,
        };

        assert_eq!(
            icons_shown(&[10, 11, 12, 13], &icons, role_of),
            [10, 71, 12, 13]
        );
        assert_eq!(
            icons_shown(&[10, 11, 12, 13], &icons, |_| None),
            [10, 11, 12, 13]
        );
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
