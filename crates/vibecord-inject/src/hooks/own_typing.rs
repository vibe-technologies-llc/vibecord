use std::{
    panic::catch_unwind,
    sync::atomic::{AtomicUsize, Ordering},
};

use iced_x86::Register;
use vibecord_control::known::silent_typing;

use super::{asm::first_call_of, kits::Kits, plugin_switches};
use crate::{
    hook::{HookError, InlineHook},
    image::{Located, MainImage},
    registry::{Found, Hook},
};

const TYPING_SOURCE: &[u8] = b"crates/client/src/ops/typing.rs";
const KEPT_ARGUMENTS: [Register; 5] = [
    Register::RSI,
    Register::RDX,
    Register::RCX,
    Register::R8,
    Register::R9,
];

static ORIGINAL: AtomicUsize = AtomicUsize::new(0);

type StartTypingFn = extern "C" fn(usize, usize, usize, usize, usize, usize);

pub fn start_typing(image: &MainImage) -> Located {
    let locations = image.locations_naming(TYPING_SOURCE);
    let sites = image.lea_references(&locations);

    let found: Vec<usize> = image
        .functions_holding(&sites)
        .into_iter()
        .map(|function| function.start)
        .filter(|&start| takes_six_arguments(image, start))
        .collect();

    match found[..] {
        [] => Located::NotFound,
        [start] => Located::At(start),
        _ => Located::Ambiguous,
    }
}

fn takes_six_arguments(image: &MainImage, function: usize) -> bool {
    image
        .function_code(function)
        .and_then(|code| first_call_of(&code))
        .is_some_and(|call| call.keeps(&KEPT_ARGUMENTS))
}

fn hides_own_typing() -> bool {
    catch_unwind(|| plugin_switches::is_on_without_waiting(silent_typing::ID)).unwrap_or(false)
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

    fn locate(&self, image: &MainImage, _kits: &Kits, _found: &mut Found) -> Located {
        start_typing(image)
    }

    unsafe fn install(
        &self,
        target: *mut u8,
        _kits: &Kits,
        _found: &Found,
    ) -> Result<InlineHook, HookError> {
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

    const FUNCTION_LEN: usize = 0x500;
    const PROLOGUE: [u8; 38] = [
        0x55, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x53, 0x48, 0x81, 0xec, 0x78, 0x03,
        0x00, 0x00, 0x44, 0x89, 0x4c, 0x24, 0x1c, 0x4d, 0x89, 0xc5, 0x49, 0x89, 0xcc, 0x49, 0x89,
        0xd7, 0x89, 0xf3, 0xe8, 0x00, 0x00, 0x00, 0x00,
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

        let functions = starts
            .iter()
            .map(|start| code + start..code + start + FUNCTION_LEN)
            .collect();

        MainImage::from_maps(PathBuf::from(PATH), &maps)
            .unwrap()
            .with_functions(functions)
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
    fn a_location_past_the_function_is_not_taken() {
        let mut memory = vec![0x90_u8; CODE_LEN * 2];

        let image = image_over(
            &mut memory,
            &[START_AT],
            &[START_AT + FUNCTION_LEN + 0x40],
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
