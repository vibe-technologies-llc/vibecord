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

const CHECK_SOURCE: &[u8] = b"crates/markup/src/suspicious_download.rs";
const LOCATION_REACH: usize = 0x100;
const PROLOGUE: &str = "55 41 57 41 56 41 55 41 54 53 48 81 ec ? ? ? ? 48 89 d1 48 89 f2 48 89 fb";
const PROLOGUE_SEARCH: usize = 0x1000;
const WRITES_NOTHING_SUSPICIOUS: [u8; 7] = [0x48, 0xc7, 0x03, 0xff, 0xff, 0xff, 0xff];
const NOTHING_SUSPICIOUS: usize = usize::MAX;
const WORD: usize = size_of::<usize>();
const ALWAYS_TRUST: &str = "always-trust";
const FILE_SETTING: &str = "file";

static CHECK_ORIGINAL: AtomicUsize = AtomicUsize::new(0);

type CheckFn = extern "C" fn(*mut usize, *const u8, usize) -> *mut usize;

fn read_word(image: &MainImage, address: usize) -> Option<usize> {
    let bytes = image.readable(address, WORD)?;

    Some(usize::from_le_bytes(bytes.try_into().ok()?))
}

pub fn locations_naming(image: &MainImage, source: &[u8]) -> Vec<usize> {
    image
        .find_data(source)
        .into_iter()
        .flat_map(|found| {
            let end = found + source.len();

            image
                .words_within(found.saturating_sub(LOCATION_REACH)..found + 1)
                .into_iter()
                .filter(move |&location| {
                    let start = read_word(image, location);
                    let len = read_word(image, location + WORD);

                    start
                        .zip(len)
                        .is_some_and(|(start, len)| start + len == end)
                })
        })
        .collect()
}

fn function_start(image: &MainImage, site: usize, prologue: &Pattern) -> Option<usize> {
    let (from, window) = image.code_before(site, PROLOGUE_SEARCH)?;

    let start = from + prologue.find_all(window).last()?;

    let body = image.code(start, site - start)?;
    let answers_nothing_suspicious = body
        .windows(WRITES_NOTHING_SUSPICIOUS.len())
        .any(|bytes| bytes == WRITES_NOTHING_SUSPICIOUS);

    answers_nothing_suspicious.then_some(start)
}

pub fn suspicious_download_check(image: &MainImage) -> Located {
    let Ok(prologue) = PROLOGUE.parse::<Pattern>() else {
        return Located::NotFound;
    };

    let locations = locations_naming(image, CHECK_SOURCE);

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

fn trusts_every_file() -> bool {
    catch_unwind(|| plugin_switches::is_switched_on(ALWAYS_TRUST, FILE_SETTING)).unwrap_or(false)
}

extern "C" fn check_detour(out: *mut usize, url: *const u8, len: usize) -> *mut usize {
    if trusts_every_file() {
        unsafe { out.write(NOTHING_SUSPICIOUS) };

        return out;
    }

    let original: CheckFn =
        unsafe { std::mem::transmute::<usize, CheckFn>(CHECK_ORIGINAL.load(Ordering::Acquire)) };

    original(out, url, len)
}

pub struct DownloadTrust;

impl Hook for DownloadTrust {
    fn id(&self) -> &'static str {
        "download-trust"
    }

    fn summary(&self) -> &'static str {
        "treats every download link as safe, so no dangerous download warning comes first (Always \
         Trust)"
    }

    fn locate(&self, image: &MainImage) -> Located {
        suspicious_download_check(image)
    }

    unsafe fn install(&self, target: *mut u8) -> Result<InlineHook, HookError> {
        let installed = unsafe {
            InlineHook::install_with(target, check_detour as *const u8, |trampoline| {
                CHECK_ORIGINAL.store(trampoline as usize, Ordering::Release);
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
    const CHECK_AT: usize = 0x100;
    const NONE_AT: usize = 0x180;
    const LEA_AT: usize = 0x400;
    const PATH_AT: usize = 0x10;
    const LOCATION_AT: usize = 0x100;
    const PATH: &str = "/opt/phoenix/bin/discord-phoenix";
    const FULL_PATH: &[u8] = b"external/libdiscord/crates/markup/src/suspicious_download.rs";

    const CHECK: [u8; 26] = [
        0x55, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x53, 0x48, 0x81, 0xec, 0x28, 0x01,
        0x00, 0x00, 0x48, 0x89, 0xd1, 0x48, 0x89, 0xf2, 0x48, 0x89, 0xfb,
    ];

    fn put(buffer: &mut [u8], at: usize, bytes: &[u8]) {
        buffer[at..at + bytes.len()].copy_from_slice(bytes);
    }

    fn image_over(memory: &mut [u8], writes_none: bool, location_len: usize) -> MainImage {
        let code = memory.as_ptr() as usize;
        let data = code + CODE_LEN;
        let full_path = data + PATH_AT;
        let location = (data + LOCATION_AT).next_multiple_of(WORD);
        let lea = code + LEA_AT;

        put(memory, CHECK_AT, &CHECK);
        if writes_none {
            put(memory, NONE_AT, &WRITES_NOTHING_SUSPICIOUS);
        }
        put(memory, LEA_AT, &[0x4c, 0x8d, 0x05]);
        put(
            memory,
            LEA_AT + 3,
            &(location.wrapping_sub(lea + 7) as i32).to_le_bytes(),
        );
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
    fn finds_the_check_behind_its_panic_location() {
        let mut memory = vec![0x90_u8; CODE_LEN * 2];

        let image = image_over(&mut memory, true, FULL_PATH.len());
        let code = memory.as_ptr() as usize;

        assert_eq!(
            suspicious_download_check(&image),
            Located::At(code + CHECK_AT)
        );
    }

    #[test]
    fn a_function_that_never_answers_nothing_suspicious_is_not_taken() {
        let mut memory = vec![0x90_u8; CODE_LEN * 2];

        let image = image_over(&mut memory, false, FULL_PATH.len());

        assert_eq!(suspicious_download_check(&image), Located::NotFound);
    }

    #[test]
    fn a_location_of_another_file_is_not_taken() {
        let mut memory = vec![0x90_u8; CODE_LEN * 2];

        let image = image_over(&mut memory, true, FULL_PATH.len() - 3);

        assert_eq!(suspicious_download_check(&image), Located::NotFound);
    }
}
