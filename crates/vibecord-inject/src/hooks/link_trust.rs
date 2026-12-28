use std::{
    collections::BTreeSet,
    ffi::c_void,
    panic::catch_unwind,
    sync::atomic::{AtomicUsize, Ordering},
};

use iced_x86::{Instruction, Register};
use vibecord_control::known::always_trust;

use super::{
    asm::{direct_call_target, first_call_of},
    kits::Kits,
    plugin_switches,
};
use crate::{
    hook::{HookError, InlineHook},
    image::{Located, MainImage},
    registry::{Found, Hook},
};

const TRUSTED_KEY: &[u8] = b"libdiscord.masked_link.trusted";
const SEARCH_RADIUS: usize = 0x20000;
const GETTER_LEA_WITHIN: usize = 0x20;

static TRUST_ORIGINAL: AtomicUsize = AtomicUsize::new(0);

type TrustFn = extern "C" fn(*const c_void, *const u8, usize) -> bool;

pub fn trust_check(image: &MainImage) -> Located {
    let descriptors: Vec<usize> = image
        .find_data(TRUSTED_KEY)
        .into_iter()
        .flat_map(|key| image.words_within(key..key + 1))
        .collect();

    let getters: Vec<usize> = image
        .lea_references(&descriptors)
        .into_iter()
        .filter_map(|lea| {
            let getter = image.function_at(lea)?.start;

            (lea - getter < GETTER_LEA_WITHIN).then_some(getter)
        })
        .collect();

    let found: BTreeSet<usize> = getters
        .iter()
        .flat_map(|getter| {
            image.functions_between(getter.saturating_sub(SEARCH_RADIUS)..getter + SEARCH_RADIUS)
        })
        .map(|function| function.start)
        .filter(|&function| {
            image
                .function_code(function)
                .is_some_and(|code| looks_the_host_up(&code, &getters))
        })
        .collect();

    match found.into_iter().collect::<Vec<_>>()[..] {
        [] => Located::NotFound,
        [start] => Located::At(start),
        _ => Located::Ambiguous,
    }
}

fn looks_the_host_up(code: &[Instruction], getters: &[usize]) -> bool {
    let Some(call) = first_call_of(code) else {
        return false;
    };

    direct_call_target(&code[call.at]).is_some_and(|target| getters.contains(&target))
        && call.keeps(&[Register::RSI, Register::RDX])
        && !call.keeps(&[Register::RCX])
        && [Register::RDI, Register::RSI]
            .iter()
            .any(|&argument| call.passes(argument) == Some(Register::RDI))
}

pub fn trusts_everything() -> bool {
    catch_unwind(|| plugin_switches::is_switched_on(always_trust::ID, always_trust::DOMAIN))
        .unwrap_or(false)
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

    fn locate(&self, image: &MainImage, _kits: &Kits, _found: &mut Found) -> Located {
        trust_check(image)
    }

    unsafe fn install(
        &self,
        target: *mut u8,
        _kits: &Kits,
        _found: &Found,
    ) -> Result<InlineHook, HookError> {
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

    const CALL_LEN: usize = 5;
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

        let functions = [GETTER_AT, CHECK_AT]
            .map(|start| code + start..code + start + 0x100)
            .to_vec();

        MainImage::from_maps(PathBuf::from(PATH), &maps)
            .unwrap()
            .with_functions(functions)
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
