use std::{
    collections::BTreeSet,
    panic::catch_unwind,
    sync::atomic::{AtomicUsize, Ordering},
};

use super::{download_trust::locations_naming, plugin_switches};
use crate::{
    hook::{HookError, InlineHook},
    image::{Located, MainImage},
    registry::Hook,
    scan::Pattern,
};

const PLUGIN: &str = "silent-typing";
const TYPING_SOURCE: &[u8] = b"crates/client/src/ops/typing.rs";
const START_TYPING: &str = "55 41 57 41 56 41 55 41 54 53 48 81 ec ? ? ? ? 44 89 4c 24 ? \
                            4d 89 c5 49 89 cc 49 89 d7 89 f3";
const LOCATION_REACH: usize = 0x400;

static ORIGINAL: AtomicUsize = AtomicUsize::new(0);

type StartTypingFn = extern "C" fn(usize, usize, usize, usize, usize, usize);

fn function_start(image: &MainImage, site: usize, prologue: &Pattern) -> Option<usize> {
    let (from, window) = image.code_before(site, LOCATION_REACH)?;

    Some(from + prologue.find_all(window).last()?)
}

pub fn start_typing(image: &MainImage) -> Located {
    let Ok(prologue) = START_TYPING.parse::<Pattern>() else {
        return Located::NotFound;
    };

    let locations = locations_naming(image, TYPING_SOURCE);

    let found: BTreeSet<usize> = image
        .lea_references(&locations)
        .into_iter()
        .filter_map(|site| function_start(image, site, &prologue))
        .collect();

    match found.into_iter().collect::<Vec<_>>()[..] {
        [] => Located::NotFound,
        [start] => Located::At(start),
        _ => Located::Ambiguous,
    }
}

fn hides_own_typing() -> bool {
    catch_unwind(|| plugin_switches::is_on_without_waiting(PLUGIN)).unwrap_or(false)
}

extern "C" fn start_typing_detour(
    client: usize,
    kind: usize,
    channel: usize,
    first: usize,
    second: usize,
    flag: usize,
) {
    if hides_own_typing() {
        return;
    }

    let original =
        unsafe { std::mem::transmute::<usize, StartTypingFn>(ORIGINAL.load(Ordering::Acquire)) };

    original(client, kind, channel, first, second, flag)
}

pub struct OwnTyping;

impl Hook for OwnTyping {
    fn id(&self) -> &'static str {
        "own-typing"
    }

    fn summary(&self) -> &'static str {
        "keeps the client from showing you as typing, with no typing dots on your own avatar \
         (Silent Typing)"
    }

    fn locate(&self, image: &MainImage) -> Located {
        start_typing(image)
    }

    unsafe fn install(&self, target: *mut u8) -> Result<InlineHook, HookError> {
        let installed = unsafe {
            InlineHook::install_with(target, start_typing_detour as *const u8, |trampoline| {
                ORIGINAL.store(trampoline as usize, Ordering::Release);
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

    const CODE_LEN: usize = 0x1000;
    const START_AT: usize = 0x100;
    const LEA_AT: usize = 0x300;
    const PATH_AT: usize = 0x10;
    const LOCATION_AT: usize = 0x100;
    const WORD: usize = size_of::<usize>();
    const PATH: &str = "/opt/phoenix/bin/discord-phoenix";
    const FULL_PATH: &[u8] = b"external/libdiscord/crates/client/src/ops/typing.rs";

    const PROLOGUE: [u8; 33] = [
        0x55, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x53, 0x48, 0x81, 0xec, 0x78, 0x03,
        0x00, 0x00, 0x44, 0x89, 0x4c, 0x24, 0x1c, 0x4d, 0x89, 0xc5, 0x49, 0x89, 0xcc, 0x49, 0x89,
        0xd7, 0x89, 0xf3,
    ];

    fn put(buffer: &mut [u8], at: usize, bytes: &[u8]) {
        buffer[at..at + bytes.len()].copy_from_slice(bytes);
    }

    fn image_over(
        memory: &mut [u8],
        starts: &[usize],
        leas: &[usize],
        location_len: usize,
    ) -> MainImage {
        let code = memory.as_ptr() as usize;
        let data = code + CODE_LEN;
        let full_path = data + PATH_AT;
        let location = (data + LOCATION_AT).next_multiple_of(WORD);

        for &start in starts {
            put(memory, start, &PROLOGUE);
        }
        for &at in leas {
            let lea = code + at;

            put(memory, at, &[0x4c, 0x8d, 0x0d]);
            put(
                memory,
                at + 3,
                &(location.wrapping_sub(lea + 7) as i32).to_le_bytes(),
            );
        }
        put(memory, CODE_LEN + PATH_AT, FULL_PATH);
        put(memory, location - code, &full_path.to_le_bytes());
        put(memory, location - code + WORD, &location_len.to_le_bytes());

        let maps = format!(
            "{code:x}-{data:x} r-xp 0 00:00 1  {PATH}\n{data:x}-{end:x} r--p 0 00:00 1  {PATH}\n",
            end = data + CODE_LEN,
        );

        MainImage::from_maps(PathBuf::from(PATH), &maps).unwrap()
    }

    #[test]
    fn finds_start_typing_behind_its_panic_locations() {
        let mut memory = vec![0x90_u8; CODE_LEN * 2];

        let image = image_over(
            &mut memory,
            &[START_AT],
            &[LEA_AT, LEA_AT + 0x40],
            FULL_PATH.len(),
        );
        let code = memory.as_ptr() as usize;

        assert_eq!(start_typing(&image), Located::At(code + START_AT));
    }

    #[test]
    fn a_location_far_past_the_prologue_is_not_taken() {
        let mut memory = vec![0x90_u8; CODE_LEN * 2];

        let image = image_over(
            &mut memory,
            &[START_AT],
            &[START_AT + LOCATION_REACH + 0x40],
            FULL_PATH.len(),
        );

        assert_eq!(start_typing(&image), Located::NotFound);
    }

    #[test]
    fn a_location_of_another_file_is_not_taken() {
        let mut memory = vec![0x90_u8; CODE_LEN * 2];

        let image = image_over(&mut memory, &[START_AT], &[LEA_AT], FULL_PATH.len() - 3);

        assert_eq!(start_typing(&image), Located::NotFound);
    }

    #[test]
    fn two_functions_with_the_prologue_are_ambiguous() {
        let mut memory = vec![0x90_u8; CODE_LEN * 2];

        let image = image_over(
            &mut memory,
            &[START_AT, 0x800],
            &[LEA_AT, 0x900],
            FULL_PATH.len(),
        );

        assert_eq!(start_typing(&image), Located::Ambiguous);
    }
}
