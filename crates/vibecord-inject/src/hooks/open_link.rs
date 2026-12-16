use std::{
    ffi::c_void,
    panic::{AssertUnwindSafe, catch_unwind},
    sync::atomic::{AtomicUsize, Ordering},
    time::Duration,
};

use iced_x86::{Instruction, Mnemonic, OpKind, Register};
use tracing::{info, warn};
use vibecord_control::Client;

use super::{
    asm::{decode_at, last_before},
    message_menu, settings_view,
};
use crate::{
    hook::{HookError, InlineHook},
    image::{Located, MainImage},
    registry::Hook,
    scan::Pattern,
};

const OPENER_ANCHOR: &[u8] = b"the OpenURI portal didn't open a link";
const OPENER_PROLOGUE: &str = "55 41 57 41 56 41 55 41 54 53 48 81 ec 00 10 00 00 \
     48 c7 04 24 00 00 00 00 48";
const OPENER_SEARCH_WINDOW: usize = 0x4000;
const OPENER_ENTRY_BYTES: usize = 0x80;
const SAVED_ARGUMENTS: [Register; 4] = [Register::RSI, Register::RDX, Register::RCX, Register::R8];
const CONTROL_TIMEOUT: Duration = Duration::from_millis(250);

static OPEN_ORIGINAL: AtomicUsize = AtomicUsize::new(0);

const REFUSED_LINK: &str = "";

type OpenOutcome = usize;
type OpenFn = extern "C" fn(*const c_void, *const u8, usize, *const u8, usize) -> OpenOutcome;

pub fn opener(image: &MainImage) -> Located {
    let anchors = image.find_data(OPENER_ANCHOR);
    let sites = image.lea_references(&anchors);
    let Some(&first) = sites.iter().min() else {
        return Located::NotFound;
    };

    let Ok(prologue) = OPENER_PROLOGUE.parse::<Pattern>() else {
        return Located::NotFound;
    };
    let Some(start) = last_before(image, first, OPENER_SEARCH_WINDOW, &prologue) else {
        return Located::NotFound;
    };

    if !checks_the_scheme_first(&decode_at(image, start, OPENER_ENTRY_BYTES)) {
        return Located::NotFound;
    }

    if sites.iter().all(|site| site - start < OPENER_SEARCH_WINDOW) {
        Located::At(start)
    } else {
        Located::Ambiguous
    }
}

fn register_copy(instruction: &Instruction) -> Option<(Register, Register)> {
    (instruction.mnemonic() == Mnemonic::Mov
        && instruction.op0_kind() == OpKind::Register
        && instruction.op1_kind() == OpKind::Register)
        .then(|| (instruction.op0_register(), instruction.op1_register()))
}

fn saves(instruction: &Instruction, argument: Register) -> bool {
    instruction.mnemonic() == Mnemonic::Mov
        && instruction.op1_kind() == OpKind::Register
        && instruction.op1_register() == argument
        && !matches!(instruction.op0_register(), Register::RDI | Register::RSI)
}

fn checks_the_scheme_first(entry: &[Instruction]) -> bool {
    let Some(call) = entry
        .iter()
        .position(|instruction| instruction.mnemonic() == Mnemonic::Call)
    else {
        return false;
    };
    let Some(before) = call.checked_sub(2) else {
        return false;
    };

    let passes_the_url = register_copy(&entry[before]) == Some((Register::RDI, Register::RSI))
        && register_copy(&entry[before + 1]) == Some((Register::RSI, Register::RDX));
    let keeps_its_arguments = SAVED_ARGUMENTS.iter().all(|&argument| {
        entry[..before]
            .iter()
            .any(|instruction| saves(instruction, argument))
    });

    passes_the_url && keeps_its_arguments
}

fn app_link(url: &str) -> Option<String> {
    let link = Client::from_env(CONTROL_TIMEOUT)
        .and_then(|mut client| client.open_link(url))
        .inspect_err(
            |error| warn!(%error, "asking the plugins about a link failed, so it opens as it is"),
        )
        .ok()?;

    (link != url).then_some(link)
}

fn replacement(url: *const u8, len: usize) -> Option<String> {
    let bytes = unsafe { std::slice::from_raw_parts(url, len) };
    let url = std::str::from_utf8(bytes).ok()?;

    let link = app_link(url)?;

    info!(%link, "a plugin opens this link in its app");

    Some(link)
}

fn page_link(url: *const u8, len: usize) -> bool {
    let bytes = unsafe { std::slice::from_raw_parts(url, len) };

    std::str::from_utf8(bytes)
        .is_ok_and(|url| settings_view::follow(url) || message_menu::follow(url))
}

extern "C" fn open_detour(
    opener: *const c_void,
    url: *const u8,
    len: usize,
    token: *const u8,
    token_len: usize,
) -> OpenOutcome {
    let original: OpenFn =
        unsafe { std::mem::transmute::<usize, OpenFn>(OPEN_ORIGINAL.load(Ordering::Acquire)) };

    if catch_unwind(AssertUnwindSafe(|| page_link(url, len))).unwrap_or(false) {
        return original(
            opener,
            REFUSED_LINK.as_ptr(),
            REFUSED_LINK.len(),
            token,
            token_len,
        );
    }

    let replaced = catch_unwind(AssertUnwindSafe(|| replacement(url, len)))
        .ok()
        .flatten();

    match replaced {
        Some(link) => original(opener, link.as_ptr(), link.len(), token, token_len),
        None => original(opener, url, len, token, token_len),
    }
}

pub struct OpenLink;

impl Hook for OpenLink {
    fn id(&self) -> &'static str {
        "open-link"
    }

    fn summary(&self) -> &'static str {
        "lets plugins rewrite a link before Phoenix opens it (Open In App)"
    }

    fn locate(&self, image: &MainImage) -> Located {
        opener(image)
    }

    unsafe fn install(&self, target: *mut u8) -> Result<InlineHook, HookError> {
        let installed = unsafe {
            InlineHook::install_with(target, open_detour as *const u8, |trampoline| {
                OPEN_ORIGINAL.store(trampoline as usize, Ordering::Release);
            })
        }?;

        settings_view::enable_links();

        Ok(installed)
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    const CODE_LEN: usize = 0x200;
    const OPENER_AT: usize = 0x40;
    const ANCHOR_SITE: usize = 0x120;
    const ANCHOR_AT: usize = 0x10;
    const PATH: &str = "/opt/phoenix/bin/discord-phoenix";

    const PROLOGUE: [u8; 60] = [
        0x55, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x53, 0x48, 0x81, 0xec, 0x00, 0x10,
        0x00, 0x00, 0x48, 0xc7, 0x04, 0x24, 0x00, 0x00, 0x00, 0x00, 0x48, 0x81, 0xec, 0xe8, 0x0e,
        0x00, 0x00, 0x4c, 0x89, 0x84, 0x24, 0x90, 0x01, 0x00, 0x00, 0x49, 0x89, 0xcc, 0x49, 0x89,
        0xd5, 0x48, 0x89, 0xf5, 0x48, 0x89, 0xf7, 0x48, 0x89, 0xd6, 0xe8, 0x00, 0x01, 0x00, 0x00,
    ];
    const SECOND_ARGUMENT_COPY: usize = 54;

    fn put(buffer: &mut [u8], at: usize, bytes: &[u8]) {
        buffer[at..at + bytes.len()].copy_from_slice(bytes);
    }

    fn image_over(memory: &mut [u8], anchored: bool) -> MainImage {
        let code = memory.as_ptr() as usize;
        let data = code + CODE_LEN;
        let next = code + ANCHOR_SITE + 7;

        let displacement = (data + ANCHOR_AT).wrapping_sub(next) as i32;

        put(memory, OPENER_AT, &PROLOGUE);
        put(memory, ANCHOR_SITE, &[0x48, 0x8d, 0x3d]);
        put(memory, ANCHOR_SITE + 3, &displacement.to_le_bytes());

        if anchored {
            put(memory, CODE_LEN + ANCHOR_AT, OPENER_ANCHOR);
        }

        let maps = format!(
            "{code:x}-{data:x} r-xp 0 00:00 1  {PATH}\n{data:x}-{end:x} r--p 0 00:00 1  {PATH}\n",
            end = data + CODE_LEN,
        );

        MainImage::from_maps(PathBuf::from(PATH), &maps).unwrap()
    }

    #[test]
    fn finds_the_opener_from_its_portal_message() {
        let mut memory = vec![0x90_u8; CODE_LEN * 2];

        let image = image_over(&mut memory, true);
        let code = memory.as_ptr() as usize;

        assert_eq!(opener(&image), Located::At(code + OPENER_AT));
    }

    #[test]
    fn without_the_message_there_is_no_opener() {
        let mut memory = vec![0x90_u8; CODE_LEN * 2];

        let image = image_over(&mut memory, false);

        assert_eq!(opener(&image), Located::NotFound);
    }

    #[test]
    fn a_prologue_that_differs_is_not_taken() {
        let mut memory = vec![0x90_u8; CODE_LEN * 2];

        let image = image_over(&mut memory, true);

        memory[OPENER_AT + SECOND_ARGUMENT_COPY] = 0xd7;

        assert_eq!(opener(&image), Located::NotFound);
    }
}
