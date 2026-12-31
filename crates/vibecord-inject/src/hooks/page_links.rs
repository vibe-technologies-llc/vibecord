use std::{
    ffi::c_void,
    panic::{AssertUnwindSafe, catch_unwind},
};

#[cfg(any(not(windows), test))]
use iced_x86::{Decoder, DecoderOptions};
use iced_x86::{Instruction, Mnemonic, OpKind, Register};
use parking_lot::Mutex;

#[cfg(not(windows))]
use super::asm::{first_call_of, last_before};
use super::{
    asm::read_word,
    ffi::{Original, Scratch, function},
    kits::{KitId, Kits},
    settings_view,
};
use crate::{
    hook::{HookError, InlineHook},
    image::{Located, MainImage},
    registry::{Found, Hook, Need},
    scan::Pattern,
};

#[cfg(not(windows))]
const URL_SOURCE: &[u8] = b"mana-foundation/src/external_url.rs";
// Windows embeds a shorter source-location path. The filename remains enough
// to identify the surrounding source-location record.
#[cfg(windows)]
const URL_SOURCE: &[u8] = b"external_url.rs";
#[cfg(not(windows))]
const SPAWN_CALL_WITHIN: usize = 0x20;
#[cfg(not(windows))]
const OPENER_PROLOGUE: &str = "55 41 57 41 56 41 55 41 54 53 48 81 ec";
#[cfg(windows)]
const OPENER_PROLOGUE_WIN64: &str = "55 41 57 41 56 41 55 41 54 56 57 53 48 81 ec ? ? ? ? \
     48 8d ac 24 ? ? ? ? 48 c7 85 ? ? ? ? fe ff ff ff \
     4c 89 cb 4d 89 c6 48 89 d7 49 89 cc";
#[cfg(not(windows))]
const PROLOGUE_SEARCH: usize = 0x200;
#[cfg(not(windows))]
const MIN_CALLERS: usize = 3;
const REFRESH_OF_A_SHARED_INVALIDATOR: &str = "48 89 f8 48 8b bf ? ? ? ? 48 b9 ff ff ff ff ff ff ff 7f 48 39 4f 10 73 ? 0f b6 4f ? 80 c1 fd \
     80 f9 fd 77 ? c6 80 ? ? ? ? 01 be 01 00 00 00 e9";
const REFRESH_OF_AN_OWN_INVALIDATOR: &str = "48 8b 87 ? ? ? ? 48 b9 ff ff ff ff ff ff ff 7f 48 39 48 10 73 ? 0f b6 40 ? 04 fd 3c fd 77 ? \
     c6 87 ? ? ? ? 01 48 81 c7 ? ? ? ? be 01 00 00 00 ff 25";
// Win64 uses RCX for the window and an 8-bit second argument.  The structural
// body (shared invalidator, discriminant check, dirty bit, then tail call)
// stays stable across the Windows Discord builds without retaining an RVA.
#[cfg(windows)]
const REFRESH_WIN64: &str = "48 83 ec ? 48 89 c8 48 8b 89 ? ? ? ? 48 ba ff ff ff ff ff ff ff 7f \
     48 39 51 10 73 ? 0f b6 51 ? 80 c2 fd 80 fa fd 77 ? c6 80 ? ? ? ? 01 b2 01 \
     48 83 c4 ? e9";
const WINDOW_REFRESHES: &[&str] = &[
    REFRESH_OF_A_SHARED_INVALIDATOR,
    REFRESH_OF_AN_OWN_INVALIDATOR,
    #[cfg(windows)]
    REFRESH_WIN64,
];
const ROUTER: &str = "41 57 41 56 41 55 41 54 53 48 83 ec 10 48 89 cb 49 89 d7 49 89 f6 49 89 fc \
     48 89 cf ff 15 ? ? ? ? 48 85 c0 74 ? 48 8b 08 48 ff 01 74 ? 4c 8b 28 48 8b 40 08 4c 89 2c 24 \
     48 89 44 24 ? 48 8b 48 10 48 ff c9 48 83 e1 f0 4a 8d 3c 29 48 83 c7 10 4c 89 e6 4c 89 f2 4c \
     89 f9 49 89 d8 ff 50 ? 49 ff 4d 00";
const REFUSED_LINK: &str = "";
const SPAWNED_TASK_BYTES: usize = 0x1000;

static OPEN_URL_ORIGINAL: Original<usize> = Original::new();
static OPENER: Mutex<Option<UrlOpener>> = Mutex::new(None);

type SpawningOpen = extern "C" fn(*mut u8, *const c_void, *const u8, usize) -> *mut u8;
type RoutedOpen = extern "C-unwind" fn(*const u8, usize, *mut c_void, *mut c_void);
type PlatformOpen = extern "C" fn(*mut c_void, *const u8, usize);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UrlOpener {
    Spawning { entry: usize },
    Routed { entry: usize, platform: usize },
}

impl UrlOpener {
    fn entry(self) -> usize {
        match self {
            Self::Spawning { entry } | Self::Routed { entry, .. } => entry,
        }
    }

    pub fn open(self, app: *mut c_void, url: *const u8, len: usize) {
        match self {
            Self::Spawning { entry } => {
                let spawned = Box::leak(Scratch::<SPAWNED_TASK_BYTES>::zeroed());
                let open = function::<SpawningOpen>(entry);

                open(spawned.at(), app, url, len);
            }

            Self::Routed { platform, .. } => {
                let open = function::<PlatformOpen>(platform);

                open(app, url, len);
            }
        }
    }
}

#[cfg(not(windows))]
fn calls_a_slot_soon(image: &MainImage, site: usize) -> bool {
    let Some(code) = image.code(site, SPAWN_CALL_WITHIN) else {
        return false;
    };

    Decoder::with_ip(64, code, site as u64, DecoderOptions::NONE)
        .into_iter()
        .take_while(|instruction| !instruction.is_invalid())
        .any(|instruction| {
            instruction.mnemonic() == Mnemonic::Call && instruction.is_ip_rel_memory_operand()
        })
}

#[cfg(not(windows))]
pub fn pick_opener(candidates: &[(usize, usize)]) -> Located {
    let mut ranked: Vec<(usize, usize)> = candidates
        .iter()
        .copied()
        .filter(|(_, callers)| *callers >= MIN_CALLERS)
        .collect();

    ranked.sort_by_key(|(start, callers)| (std::cmp::Reverse(*callers), *start));
    ranked.dedup();

    match ranked[..] {
        [] => Located::NotFound,
        [(start, _)] => Located::At(start),
        [(start, most), (_, next), ..] if most > next => Located::At(start),
        _ => Located::Ambiguous,
    }
}

fn copied_from(instructions: &[Instruction], register: Register) -> Option<Register> {
    instructions
        .iter()
        .find(|instruction| {
            instruction.mnemonic() == Mnemonic::Mov
                && instruction.op0_kind() == OpKind::Register
                && instruction.op1_kind() == OpKind::Register
                && instruction.op1_register() == register
        })
        .map(Instruction::op0_register)
}

fn last_copy_into(instructions: &[Instruction], register: Register) -> Option<Register> {
    instructions
        .iter()
        .rev()
        .take_while(|instruction| {
            !matches!(
                instruction.mnemonic(),
                Mnemonic::Ret | Mnemonic::Call | Mnemonic::Jmp
            )
        })
        .find(|instruction| {
            instruction.op_count() > 0
                && instruction.op0_kind() == OpKind::Register
                && instruction.op0_register() == register
        })
        .filter(|instruction| {
            instruction.mnemonic() == Mnemonic::Mov && instruction.op1_kind() == OpKind::Register
        })
        .map(Instruction::op1_register)
}

fn hand_over_slot(instructions: &[Instruction]) -> Option<usize> {
    let url = copied_from(instructions, Register::RDI)?;
    let len = copied_from(instructions, Register::RSI)?;
    let app = copied_from(instructions, Register::RCX)?;

    let mut slots = instructions
        .iter()
        .enumerate()
        .filter(|(_, instruction)| {
            instruction.mnemonic() == Mnemonic::Jmp && instruction.is_ip_rel_memory_operand()
        })
        .filter(|(index, _)| {
            let before = &instructions[..*index];

            last_copy_into(before, Register::RDI) == Some(app)
                && last_copy_into(before, Register::RSI) == Some(url)
                && last_copy_into(before, Register::RDX) == Some(len)
        })
        .map(|(_, jump)| jump.ip_rel_memory_address() as usize);

    let slot = slots.next()?;

    slots.next().is_none().then_some(slot)
}

fn routed_opener(image: &MainImage) -> Option<UrlOpener> {
    let router: Pattern = ROUTER.parse().ok()?;

    let handing_over: Vec<UrlOpener> = image
        .find_shaped(&router)
        .into_iter()
        .filter_map(|entry| {
            let slot = hand_over_slot(&image.function_code(entry)?)?;
            let platform = read_word(image, slot).filter(|target| image.is_code(*target))?;

            Some(UrlOpener::Routed { entry, platform })
        })
        .collect();

    match handing_over[..] {
        [opener] => Some(opener),
        _ => None,
    }
}

#[cfg(not(windows))]
fn takes_a_link_for_the_app(image: &MainImage, entry: usize) -> bool {
    image
        .function_code(entry)
        .as_deref()
        .and_then(first_call_of)
        .is_some_and(|call| {
            call.passes(Register::RDI) == Some(Register::RSI)
                && call.keeps(&[Register::RDI, Register::RSI, Register::RDX, Register::RCX])
        })
}

pub fn url_opener(image: &MainImage) -> Result<UrlOpener, Located> {
    match spawning_opener(image) {
        Located::At(entry) => Ok(UrlOpener::Spawning { entry }),
        missing => routed_opener(image).ok_or(missing),
    }
}

#[cfg(windows)]
fn spawning_opener(image: &MainImage) -> Located {
    let Ok(prologue) = OPENER_PROLOGUE_WIN64.parse::<Pattern>() else {
        return Located::NotFound;
    };
    let locations = image.locations_naming(URL_SOURCE);
    let sites = image.lea_references(&locations);

    // The source record identifies the external URL implementation. The
    // prologue proves the native four-argument shape: out, app, URL bytes,
    // and URL length in RCX/RDX/R8/R9.
    let mut entries: Vec<usize> = image
        .functions_holding(&sites)
        .into_iter()
        .filter_map(|function| {
            let code = image.code(function.start, 64)?;
            (prologue.find_all(code) == [0]).then_some(function.start)
        })
        .collect();
    entries.sort_unstable();
    entries.dedup();

    match entries[..] {
        [] => Located::NotFound,
        [entry] => Located::At(entry),
        _ => Located::Ambiguous,
    }
}

#[cfg(not(windows))]
fn spawning_opener(image: &MainImage) -> Located {
    let Ok(prologue) = OPENER_PROLOGUE.parse::<Pattern>() else {
        return Located::NotFound;
    };

    let locations = image.locations_naming(URL_SOURCE);

    let mut starts: Vec<usize> = image
        .lea_references(&locations)
        .into_iter()
        .filter(|site| calls_a_slot_soon(image, *site))
        .filter_map(|site| last_before(image, site, PROLOGUE_SEARCH, &prologue))
        .collect();

    starts.sort_unstable();
    starts.dedup();
    starts.retain(|start| takes_a_link_for_the_app(image, *start));

    let candidates: Vec<(usize, usize)> = starts
        .into_iter()
        .map(|start| {
            let slots = image.words_within(start..start + 1);

            (start, image.call_references(&slots).len())
        })
        .collect();

    pick_opener(&candidates)
}

pub fn publish(opener: UrlOpener) {
    *OPENER.lock() = Some(opener);
}

pub fn located_opener() -> Option<UrlOpener> {
    *OPENER.lock()
}

fn starts_a_function(image: &MainImage, address: usize) -> bool {
    image
        .function_at(address)
        .is_none_or(|function| function.start == address)
}

pub fn window_refresh(image: &MainImage) -> Located {
    let refreshes: Vec<usize> = WINDOW_REFRESHES
        .iter()
        .filter_map(|refresh| refresh.parse::<Pattern>().ok())
        .flat_map(|refresh| image.find_all(&refresh))
        .filter(|&address| starts_a_function(image, address))
        .collect();

    match refreshes[..] {
        [] => Located::NotFound,
        [refresh] => Located::At(refresh),
        _ => Located::Ambiguous,
    }
}

fn page_link(url: *const u8, len: usize) -> bool {
    let bytes = unsafe { std::slice::from_raw_parts(url, len) };

    std::str::from_utf8(bytes).is_ok_and(settings_view::follow)
}

fn follows_page_link(url: *const u8, len: usize) -> bool {
    let followed = catch_unwind(AssertUnwindSafe(|| page_link(url, len))).unwrap_or(false);

    if followed {
        let _ = catch_unwind(settings_view::redraw);
    }

    followed
}

extern "C-unwind" fn routed_detour(
    url: *const u8,
    len: usize,
    window: *mut c_void,
    app: *mut c_void,
) {
    if follows_page_link(url, len) {
        return;
    }

    let original = function::<RoutedOpen>(OPEN_URL_ORIGINAL.get());

    original(url, len, window, app);
}

extern "C" fn spawning_detour(
    out: *mut u8,
    app: *const c_void,
    url: *const u8,
    len: usize,
) -> *mut u8 {
    let original = function::<SpawningOpen>(OPEN_URL_ORIGINAL.get());

    if follows_page_link(url, len) {
        return original(out, app, REFUSED_LINK.as_ptr(), REFUSED_LINK.len());
    }

    original(out, app, url, len)
}

pub struct PageLinks;

impl Hook for PageLinks {
    fn id(&self) -> &'static str {
        "page-links"
    }

    fn summary(&self) -> &'static str {
        "follows the vibecord page's own links on the main thread and redraws the page"
    }

    fn requires(&self) -> &'static [Need] {
        &[
            Need::Kit(KitId::WindowRefresh),
            Need::Kit(KitId::LinkOpener),
        ]
    }

    fn locate(&self, _image: &MainImage, kits: &Kits, _found: &mut Found) -> Located {
        kits.link_opener
            .map_or(Located::NotFound, |opener| Located::At(opener.entry()))
    }

    unsafe fn install(
        &self,
        target: *mut u8,
        _kits: &Kits,
        _found: &Found,
    ) -> Result<InlineHook, HookError> {
        let detour = match located_opener() {
            Some(UrlOpener::Routed { .. }) => routed_detour as *const u8,
            Some(UrlOpener::Spawning { .. }) => spawning_detour as *const u8,
            None => return Err(HookError::Unresolved { ip: target as u64 }),
        };

        let installed = unsafe {
            InlineHook::install_with(target, detour, |trampoline| {
                OPEN_URL_ORIGINAL.set(trampoline as usize);
            })
        }?;

        settings_view::enable_links();

        Ok(installed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TAKES_THE_LINK: &str = "48 89 cb 49 89 d7 49 89 f6 49 89 fc";
    const RETURNS: &str = "48 83 c4 10 5b c3";
    const HANDS_THE_LINK_OVER: &str =
        "48 89 df 4c 89 e6 4c 89 f2 48 83 c4 10 5b 41 5c ff 25 10 00 00 00";
    const HANDS_THE_LENGTH_OVER_FIRST: &str =
        "48 89 df 4c 89 f6 4c 89 e2 48 83 c4 10 5b 41 5c ff 25 10 00 00 00";

    fn decoded(parts: &[&str]) -> Vec<Instruction> {
        let code: Vec<u8> = parts
            .iter()
            .flat_map(|part| part.split_whitespace())
            .map(|byte| u8::from_str_radix(byte, 16).unwrap())
            .collect();

        Decoder::with_ip(64, &code, 0x1000, DecoderOptions::NONE)
            .into_iter()
            .collect()
    }

    #[test]
    fn the_router_is_told_from_its_siblings_by_handing_the_link_to_the_platform() {
        let router = decoded(&[TAKES_THE_LINK, RETURNS, HANDS_THE_LINK_OVER]);
        let sibling = decoded(&[TAKES_THE_LINK, RETURNS]);
        let swapped = decoded(&[TAKES_THE_LINK, RETURNS, HANDS_THE_LENGTH_OVER_FIRST]);

        assert_eq!(hand_over_slot(&router), Some(0x1000 + 12 + 6 + 22 + 0x10));
        assert_eq!(hand_over_slot(&sibling), None);
        assert_eq!(hand_over_slot(&swapped), None);
    }

    #[cfg(not(windows))]
    #[test]
    fn the_opener_is_the_external_url_function_with_the_most_callers() {
        assert_eq!(
            pick_opener(&[(0x100, 1), (0x200, 9), (0x300, 4)]),
            Located::At(0x200)
        );
        assert_eq!(pick_opener(&[(0x200, 9), (0x300, 9)]), Located::Ambiguous);
        assert_eq!(pick_opener(&[(0x100, 2)]), Located::NotFound);
        assert_eq!(pick_opener(&[]), Located::NotFound);
    }

    #[test]
    fn each_refresh_shape_is_known_by_exactly_one_pattern() {
        let shared = "48 89 f8 48 8b bf 10 01 00 00 48 b9 ff ff ff ff ff ff ff 7f 48 39 4f 10 73 1a \
                      0f b6 4f 48 80 c1 fd 80 f9 fd 77 0e c6 80 20 01 00 00 01 be 01 00 00 00 e9 \
                      00 00 00 00";
        let own = "48 8b 87 10 01 00 00 48 b9 ff ff ff ff ff ff ff 7f 48 39 48 10 73 20 0f b6 40 48 \
                   04 fd 3c fd 77 16 c6 87 20 01 00 00 01 48 81 c7 10 01 00 00 be 01 00 00 00 ff 25 \
                   00 00 00 00";

        for (code, shape) in [(shared, 0), (own, 1)] {
            let code: Vec<u8> = code
                .split_whitespace()
                .map(|byte| u8::from_str_radix(byte, 16).unwrap())
                .collect();

            let matching: Vec<usize> = WINDOW_REFRESHES
                .iter()
                .enumerate()
                .filter(|(_, refresh)| refresh.parse::<Pattern>().unwrap().find_all(&code) == [0])
                .map(|(shape, _)| shape)
                .collect();

            assert_eq!(matching, [shape]);
        }
    }
}
