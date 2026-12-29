use std::{collections::BTreeSet, panic::catch_unwind};

use iced_x86::{Instruction, MemorySize, Mnemonic, OpKind, Register};
use vibecord_control::known::always_trust;

use super::{
    asm::{self, KEPT_REGISTERS, register_copy},
    ffi::Original,
    kits::Kits,
    plugin_switches,
};
use crate::{
    hook::{HookError, InlineHook},
    image::{Located, MainImage},
    registry::{Found, Hook},
    scan::Pattern,
};

const CHECK_SOURCE: &[u8] = b"crates/markup/src/suspicious_download.rs";
const PROLOGUE: &str = "55 41 57 41 56 41 55 41 54 53 48 81 ec ? ? ? ? 48 89 d1 48 89 f2 48 89 fb";
const PROLOGUE_SEARCH: usize = 0x1000;
const NOTHING_SUSPICIOUS: usize = usize::MAX;

static CHECK_ORIGINAL: Original<CheckFn> = Original::new();

type CheckFn = extern "C" fn(*mut usize, *const u8, usize) -> *mut usize;

fn writes_nothing_suspicious(code: &[Instruction]) -> bool {
    let mut out = vec![Register::RDI];

    for instruction in code
        .iter()
        .take_while(|instruction| instruction.mnemonic() != Mnemonic::Call)
    {
        if let Some((to, from)) = register_copy(instruction)
            && out.contains(&from)
        {
            out.push(to);
        }
    }

    let kept: Vec<Register> = out
        .into_iter()
        .filter(|register| KEPT_REGISTERS.contains(register))
        .collect();

    if kept.is_empty() {
        return false;
    }

    let stores_none = code.iter().any(|instruction| {
        instruction.mnemonic() == Mnemonic::Mov
            && instruction.op0_kind() == OpKind::Memory
            && instruction.memory_size() == MemorySize::UInt64
            && kept.contains(&instruction.memory_base())
            && asm::offset_from(instruction, instruction.memory_base()) == Some(0)
            && instruction.try_immediate(1).ok() == Some(NOTHING_SUSPICIOUS as u64)
    });

    if !stores_none {
        return false;
    }

    let has_return = code
        .iter()
        .any(|instruction| instruction.mnemonic() == Mnemonic::Ret);

    !has_return
        || code.iter().any(|instruction| {
            register_copy(instruction)
                .is_some_and(|(to, from)| to == Register::RAX && kept.contains(&from))
        })
}

fn function_start(image: &MainImage, site: usize, prologue: &Pattern) -> Option<usize> {
    if let Some(function) = image.function_at(site) {
        let code = image.function_code(function.start)?;

        return writes_nothing_suspicious(&code).then_some(function.start);
    }

    let (from, window) = image.code_before(site, PROLOGUE_SEARCH)?;

    let start = from + prologue.find_all(window).last()?;
    let code = asm::decode_at(image, start, site - start);

    writes_nothing_suspicious(&code).then_some(start)
}

pub fn suspicious_download_check(image: &MainImage) -> Located {
    let Ok(prologue) = PROLOGUE.parse::<Pattern>() else {
        return Located::NotFound;
    };

    let locations = image.locations_naming(CHECK_SOURCE);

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
    catch_unwind(|| plugin_switches::is_switched_on_now(always_trust::ID, always_trust::FILE))
        .unwrap_or(false)
}

extern "C" fn check_detour(out: *mut usize, url: *const u8, len: usize) -> *mut usize {
    if trusts_every_file() {
        unsafe { out.write(NOTHING_SUSPICIOUS) };

        return out;
    }

    let original = CHECK_ORIGINAL.get();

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

    fn locate(&self, image: &MainImage, _kits: &Kits, _found: &mut Found) -> Located {
        suspicious_download_check(image)
    }

    unsafe fn install(
        &self,
        target: *mut u8,
        _kits: &Kits,
        _found: &Found,
    ) -> Result<InlineHook, HookError> {
        let installed = unsafe {
            InlineHook::install_with(target, check_detour as *const u8, |trampoline| {
                CHECK_ORIGINAL.set(trampoline as usize);
            })
        }?;

        plugin_switches::refresh_in_background();

        Ok(installed)
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::{super::asm::WORD, *};

    const CODE_LEN: usize = 0x800;
    const CHECK_AT: usize = 0x100;
    const NONE_AT: usize = 0x180;
    const LEA_AT: usize = 0x400;
    const PATH_AT: usize = 0x10;
    const LOCATION_AT: usize = 0x100;
    const PATH: &str = "/opt/phoenix/bin/discord-phoenix";
    const FULL_PATH: &[u8] = b"external/libdiscord/crates/markup/src/suspicious_download.rs";
    const WRITES_NOTHING_SUSPICIOUS: [u8; 7] = [0x48, 0xc7, 0x03, 0xff, 0xff, 0xff, 0xff];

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

    #[test]
    fn recognises_a_check_whatever_its_prologue_or_kept_register() {
        let canary = asm::decode(
            &[
                0x41, 0x57, 0x41, 0x56, 0x53, 0x48, 0x81, 0xec, 0x50, 0x01, 0x00, 0x00, 0x49, 0x89,
                0xfe, 0xe8, 0x00, 0x00, 0x00, 0x00, 0x49, 0xc7, 0x06, 0xff, 0xff, 0xff, 0xff, 0x4c,
                0x89, 0xf0, 0xc3,
            ],
            0x1000,
        );
        let wrong_offset = asm::decode(
            &[
                0x53, 0x48, 0x89, 0xfb, 0x48, 0xc7, 0x43, 0x08, 0xff, 0xff, 0xff, 0xff, 0x48, 0x89,
                0xd8, 0xc3,
            ],
            0x1000,
        );
        let wrong_register = asm::decode(
            &[
                0x53, 0x48, 0x89, 0xfb, 0x48, 0xc7, 0x04, 0x24, 0xff, 0xff, 0xff, 0xff, 0x48, 0x89,
                0xd8, 0xc3,
            ],
            0x1000,
        );
        let wrong_return = asm::decode(
            &[
                0x53, 0x48, 0x89, 0xfb, 0x48, 0xc7, 0x03, 0xff, 0xff, 0xff, 0xff, 0x31, 0xc0, 0xc3,
            ],
            0x1000,
        );

        assert!(writes_nothing_suspicious(&canary));
        assert!(!writes_nothing_suspicious(&wrong_offset));
        assert!(!writes_nothing_suspicious(&wrong_register));
        assert!(!writes_nothing_suspicious(&wrong_return));
    }
}
