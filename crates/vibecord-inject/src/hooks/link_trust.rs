use std::{
    collections::BTreeSet,
    ffi::c_void,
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

const TRUSTED_KEY: &[u8] = b"libdiscord.masked_link.trusted";
const TRUST_CHECK: &str = "41 56 53 48 83 ec ? 48 89 d3 49 89 f6 48 89 fe 48 8d 7c 24 ? e8";
const CALL_LEN: usize = 5;
const SEARCH_RADIUS: usize = 0x10000;
const GETTER_LEA_WITHIN: usize = 0x20;
const ALWAYS_TRUST: &str = "always-trust";
const DOMAIN_SETTING: &str = "domain";

static TRUST_ORIGINAL: AtomicUsize = AtomicUsize::new(0);

type TrustFn = extern "C" fn(*const c_void, *const u8, usize) -> bool;

fn call_target(image: &MainImage, call: usize) -> Option<usize> {
    let displacement = image.code(call + 1, 4)?;
    let displacement = i32::from_le_bytes(displacement.try_into().ok()?);

    Some((call + CALL_LEN).wrapping_add_signed(displacement as isize))
}

pub fn trust_check(image: &MainImage) -> Located {
    let Ok(pattern) = TRUST_CHECK.parse::<Pattern>() else {
        return Located::NotFound;
    };

    let descriptors: Vec<usize> = image
        .find_data(TRUSTED_KEY)
        .into_iter()
        .flat_map(|key| image.words_within(key..key + 1))
        .collect();
    let getter_leas = image.lea_references(&descriptors);

    let reads_the_list = |callee: usize| {
        getter_leas
            .iter()
            .any(|lea| (callee..callee + GETTER_LEA_WITHIN).contains(lea))
    };

    let mut found = BTreeSet::new();

    for &lea in &getter_leas {
        let Some((from, window)) = image.code_around(lea, SEARCH_RADIUS) else {
            continue;
        };

        for start in pattern.find_all(window).into_iter().map(|at| from + at) {
            let call = start + pattern.len() - 1;

            if call_target(image, call).is_some_and(reads_the_list) {
                found.insert(start);
            }
        }
    }

    match found.into_iter().collect::<Vec<_>>()[..] {
        [] => Located::NotFound,
        [start] => Located::At(start),
        _ => Located::Ambiguous,
    }
}

pub fn trusts_everything() -> bool {
    catch_unwind(|| plugin_switches::is_switched_on(ALWAYS_TRUST, DOMAIN_SETTING)).unwrap_or(false)
}

extern "C" fn trust_detour(store: *const c_void, url: *const u8, len: usize) -> bool {
    if trusts_everything() {
        return true;
    }

    let original: TrustFn =
        unsafe { std::mem::transmute::<usize, TrustFn>(TRUST_ORIGINAL.load(Ordering::Acquire)) };

    original(store, url, len)
}

pub struct LinkTrust;

impl Hook for LinkTrust {
    fn id(&self) -> &'static str {
        "link-trust"
    }

    fn summary(&self) -> &'static str {
        "treats every link's site as trusted, so no warning comes first (Always Trust)"
    }

    fn locate(&self, image: &MainImage) -> Located {
        trust_check(image)
    }

    unsafe fn install(&self, target: *mut u8) -> Result<InlineHook, HookError> {
        let installed = unsafe {
            InlineHook::install_with(target, trust_detour as *const u8, |trampoline| {
                TRUST_ORIGINAL.store(trampoline as usize, Ordering::Release);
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
    const GETTER_AT: usize = 0x40;
    const CHECK_AT: usize = 0x200;
    const KEY_AT: usize = 0x10;
    const DESCRIPTOR_AT: usize = 0x80;
    const PATH: &str = "/opt/phoenix/bin/discord-phoenix";

    const GETTER: [u8; 13] = [
        0x41, 0x56, 0x53, 0x48, 0x83, 0xec, 0x68, 0x48, 0x89, 0xf2, 0x48, 0x89, 0xfb,
    ];
    const CHECK: [u8; 22] = [
        0x41, 0x56, 0x53, 0x48, 0x83, 0xec, 0x48, 0x48, 0x89, 0xd3, 0x49, 0x89, 0xf6, 0x48, 0x89,
        0xfe, 0x48, 0x8d, 0x7c, 0x24, 0x18, 0xe8,
    ];

    fn put(buffer: &mut [u8], at: usize, bytes: &[u8]) {
        buffer[at..at + bytes.len()].copy_from_slice(bytes);
    }

    fn relative(from_next: usize, to: usize) -> [u8; 4] {
        (to.wrapping_sub(from_next) as i32).to_le_bytes()
    }

    fn image_over(memory: &mut [u8], calls_getter: bool) -> MainImage {
        let code = memory.as_ptr() as usize;
        let data = code + CODE_LEN;
        let key = data + KEY_AT;
        let descriptor = (data + DESCRIPTOR_AT).next_multiple_of(8);
        let getter = code + GETTER_AT;
        let lea = getter + GETTER.len();
        let call = code + CHECK_AT + CHECK.len() - 1;

        let callee = if calls_getter { getter } else { code + 0x300 };

        put(memory, GETTER_AT, &GETTER);
        put(memory, GETTER_AT + GETTER.len(), &[0x48, 0x8d, 0x35]);
        put(
            memory,
            GETTER_AT + GETTER.len() + 3,
            &relative(lea + 7, descriptor),
        );
        put(memory, CHECK_AT, &CHECK);
        put(
            memory,
            CHECK_AT + CHECK.len(),
            &relative(call + CALL_LEN, callee),
        );
        put(memory, KEY_AT + CODE_LEN, TRUSTED_KEY);
        put(memory, descriptor - code, &key.to_le_bytes());

        let maps = format!(
            "{code:x}-{data:x} r-xp 0 00:00 1  {PATH}\n{data:x}-{end:x} r--p 0 00:00 1  {PATH}\n",
            end = data + CODE_LEN,
        );

        MainImage::from_maps(PathBuf::from(PATH), &maps).unwrap()
    }

    #[test]
    fn finds_the_check_that_reads_the_trusted_list() {
        let mut memory = vec![0x90_u8; CODE_LEN * 2];

        let image = image_over(&mut memory, true);
        let code = memory.as_ptr() as usize;

        assert_eq!(trust_check(&image), Located::At(code + CHECK_AT));
    }

    #[test]
    fn a_lookalike_calling_something_else_is_not_taken() {
        let mut memory = vec![0x90_u8; CODE_LEN * 2];

        let image = image_over(&mut memory, false);

        assert_eq!(trust_check(&image), Located::NotFound);
    }

    #[test]
    fn without_the_key_there_is_no_check() {
        let mut memory = vec![0x90_u8; CODE_LEN * 2];

        let image = image_over(&mut memory, true);

        memory[CODE_LEN + KEY_AT] = b'L';

        assert_eq!(trust_check(&image), Located::NotFound);
    }
}
