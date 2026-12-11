use std::{
    collections::BTreeSet,
    panic::catch_unwind,
    sync::atomic::{AtomicUsize, Ordering},
};

use super::plugin_switches;
use crate::{
    hook::{HookError, InlineHook},
    image::{Located, MainImage},
    registry::Hook,
    scan::Pattern,
};

const ACTION_NAME: &[u8] = b"rich_text::PastePrimary";
const NAME_FUNCTION: &str = "48 8d 05 ? ? ? ? ba ? 00 00 00 c3";
const VTABLE_REACH: usize = 0x40;
const WORD: usize = size_of::<usize>();
const DISPATCH: &str = "48 8d 15 ? ? ? ? be 01 00 00 00 4c 89 ff 4c 89 f1 49 89 d8 e8";
const PROLOGUE: &str = "55 41 57 41 56 53 48 83 ec ? 48 89 cb 49 89 d6 89 f5 49 89 ff";
const PROLOGUE_SEARCH: usize = 0x100;
const NO_MIDDLE_CLICK_PASTE: &str = "no-middle-click-paste";

static RELEASE_ORIGINAL: AtomicUsize = AtomicUsize::new(0);

type ReleaseFn = extern "C-unwind" fn(usize, usize, usize, usize);

fn matches_at(image: &MainImage, address: usize, pattern: &Pattern) -> bool {
    image
        .code(address, pattern.len())
        .is_some_and(|code| pattern.find_all(code) == [0])
}

fn action_vtables(image: &MainImage, name_function: &Pattern) -> Vec<usize> {
    image
        .lea_references(&image.find_data(ACTION_NAME))
        .into_iter()
        .filter(|&site| matches_at(image, site, name_function))
        .flat_map(|site| image.words_within(site..site + 1))
        .flat_map(|slot| {
            (WORD..=VTABLE_REACH)
                .step_by(WORD)
                .map(move |back| slot - back)
        })
        .collect()
}

pub fn middle_click_release(image: &MainImage) -> Located {
    let (Ok(name_function), Ok(dispatch), Ok(prologue)) = (
        NAME_FUNCTION.parse::<Pattern>(),
        DISPATCH.parse::<Pattern>(),
        PROLOGUE.parse::<Pattern>(),
    ) else {
        return Located::NotFound;
    };

    let vtables = action_vtables(image, &name_function);

    let found: BTreeSet<usize> = image
        .lea_references(&vtables)
        .into_iter()
        .filter(|&site| matches_at(image, site, &dispatch))
        .filter_map(|site| {
            let (from, window) = image.code_before(site, PROLOGUE_SEARCH)?;

            prologue.find_all(window).last().map(|offset| from + offset)
        })
        .collect();

    match found.into_iter().collect::<Vec<_>>()[..] {
        [] => Located::NotFound,
        [start] => Located::At(start),
        _ => Located::Ambiguous,
    }
}

fn pastes_nothing() -> bool {
    catch_unwind(|| plugin_switches::is_on(NO_MIDDLE_CLICK_PASTE)).unwrap_or(false)
}

extern "C-unwind" fn release_detour(editor: usize, pressed: usize, window: usize, cx: usize) {
    if pastes_nothing() {
        return;
    }

    let original: ReleaseFn = unsafe {
        std::mem::transmute::<usize, ReleaseFn>(RELEASE_ORIGINAL.load(Ordering::Acquire))
    };

    original(editor, pressed, window, cx)
}

pub struct PrimaryPaste;

impl Hook for PrimaryPaste {
    fn id(&self) -> &'static str {
        "primary-paste"
    }

    fn summary(&self) -> &'static str {
        "keeps a middle click from pasting the primary selection into text boxes (No Middle Click \
         Paste)"
    }

    fn locate(&self, image: &MainImage) -> Located {
        middle_click_release(image)
    }

    unsafe fn install(&self, target: *mut u8) -> Result<InlineHook, HookError> {
        let installed = unsafe {
            InlineHook::install_with(target, release_detour as *const u8, |trampoline| {
                RELEASE_ORIGINAL.store(trampoline as usize, Ordering::Release);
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
    const NAME_FN_AT: usize = 0x20;
    const RELEASE_AT: usize = 0x200;
    const DISPATCH_AT: usize = 0x260;
    const NAME_AT: usize = 0x10;
    const VTABLE_AT: usize = 0x100;
    const NAME_SLOT: usize = 0x30;
    const PATH: &str = "/opt/phoenix/bin/discord-phoenix";

    const RELEASE: [u8; 21] = [
        0x55, 0x41, 0x57, 0x41, 0x56, 0x53, 0x48, 0x83, 0xec, 0x58, 0x48, 0x89, 0xcb, 0x49, 0x89,
        0xd6, 0x89, 0xf5, 0x49, 0x89, 0xff,
    ];
    const DISPATCH_TAIL: [u8; 15] = [
        0xbe, 0x01, 0x00, 0x00, 0x00, 0x4c, 0x89, 0xff, 0x4c, 0x89, 0xf1, 0x49, 0x89, 0xd8, 0xe8,
    ];

    fn put(buffer: &mut [u8], at: usize, bytes: &[u8]) {
        buffer[at..at + bytes.len()].copy_from_slice(bytes);
    }

    fn relative(from_next: usize, to: usize) -> [u8; 4] {
        (to.wrapping_sub(from_next) as i32).to_le_bytes()
    }

    fn image_over(memory: &mut [u8], dispatches: bool) -> MainImage {
        let code = memory.as_ptr() as usize;
        let data = code + CODE_LEN;
        let name = data + NAME_AT;
        let vtable = (data + VTABLE_AT).next_multiple_of(WORD);
        let name_fn = code + NAME_FN_AT;
        let dispatch = code + DISPATCH_AT;

        put(memory, NAME_FN_AT, &[0x48, 0x8d, 0x05]);
        put(memory, NAME_FN_AT + 3, &relative(name_fn + 7, name));
        put(
            memory,
            NAME_FN_AT + 7,
            &[0xba, ACTION_NAME.len() as u8, 0, 0, 0, 0xc3],
        );
        put(memory, RELEASE_AT, &RELEASE);
        if dispatches {
            put(memory, DISPATCH_AT, &[0x48, 0x8d, 0x15]);
            put(memory, DISPATCH_AT + 3, &relative(dispatch + 7, vtable));
            put(memory, DISPATCH_AT + 7, &DISPATCH_TAIL);
        }
        put(memory, CODE_LEN + NAME_AT, ACTION_NAME);
        put(memory, vtable - code + NAME_SLOT, &name_fn.to_le_bytes());

        let maps = format!(
            "{code:x}-{data:x} r-xp 0 00:00 1  {PATH}\n{data:x}-{end:x} r--p 0 00:00 1  {PATH}\n",
            end = data + CODE_LEN,
        );

        MainImage::from_maps(PathBuf::from(PATH), &maps).unwrap()
    }

    #[test]
    fn finds_the_release_that_dispatches_paste_primary() {
        let mut memory = vec![0x90_u8; CODE_LEN * 2];

        let image = image_over(&mut memory, true);
        let code = memory.as_ptr() as usize;

        assert_eq!(middle_click_release(&image), Located::At(code + RELEASE_AT));
    }

    #[test]
    fn a_lookalike_that_dispatches_nothing_is_not_taken() {
        let mut memory = vec![0x90_u8; CODE_LEN * 2];

        let image = image_over(&mut memory, false);

        assert_eq!(middle_click_release(&image), Located::NotFound);
    }
}
