use std::{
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

const COUNT_VISIBLE: &[u8] = b"count-visible";
const DECISION_CALL: &str = "89 c7 89 d6 4c 89 f2 ff 15 ? ? ? ? 89 c5 89 d3";
const SLOT_DISPLACEMENT_AT: usize = 9;
const CALL_END_AT: usize = 13;
const CALL_SEARCH: usize = 0x800;
const DECISION_SHAPE: &str = "55 41 57 41 56 53 48 83 ec ? 89 f3 89 fd 4c 8d 74 24 ? 4c 89 f7 48 \
     89 d6 ff 15 ? ? ? ? 45 31 ff 41 80 7e ? 00 44 0f 45 fd 83 fd 01";
const WORD: usize = size_of::<usize>();
const NO_SYSTEM_BADGE: &str = "no-system-badge";

static DECISION_ORIGINAL: AtomicUsize = AtomicUsize::new(0);

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Badge {
    kind: u64,
    count: u64,
}

const NO_BADGE: Badge = Badge { kind: 0, count: 0 };

type DecisionFn = extern "C" fn(u32, u32, *const c_void) -> Badge;

fn read_word(image: &MainImage, address: usize) -> Option<usize> {
    let bytes = image.readable(address, WORD)?;

    Some(usize::from_le_bytes(bytes.try_into().ok()?))
}

fn called_through_slot(image: &MainImage, call: usize) -> Option<usize> {
    let displacement = image.code(call + SLOT_DISPLACEMENT_AT, 4)?;
    let displacement = i32::from_le_bytes(displacement.try_into().ok()?);
    let slot = (call + CALL_END_AT).wrapping_add_signed(displacement as isize);

    read_word(image, slot)
}

fn has_shape(image: &MainImage, start: usize, shape: &Pattern) -> bool {
    image
        .code(start, shape.len())
        .is_some_and(|code| shape.find_all(code) == [0])
}

pub fn badge_decision(image: &MainImage) -> Located {
    let (Ok(call), Ok(shape)) = (
        DECISION_CALL.parse::<Pattern>(),
        DECISION_SHAPE.parse::<Pattern>(),
    ) else {
        return Located::NotFound;
    };

    let sites = image.lea_references(&image.find_data(COUNT_VISIBLE));

    let mut found: Vec<usize> = sites
        .into_iter()
        .filter_map(|site| {
            let (from, window) = image.code_before(site, CALL_SEARCH)?;
            let [offset] = call.find_all(window)[..] else {
                return None;
            };

            called_through_slot(image, from + offset)
        })
        .filter(|&target| has_shape(image, target, &shape))
        .collect();

    found.sort_unstable();
    found.dedup();

    match found[..] {
        [] => Located::NotFound,
        [target] => Located::At(target),
        _ => Located::Ambiguous,
    }
}

fn hides_the_badge() -> bool {
    catch_unwind(|| plugin_switches::is_on(NO_SYSTEM_BADGE)).unwrap_or(false)
}

extern "C" fn decision_detour(kind: u32, count: u32, app: *const c_void) -> Badge {
    if hides_the_badge() {
        return NO_BADGE;
    }

    let original: DecisionFn = unsafe {
        std::mem::transmute::<usize, DecisionFn>(DECISION_ORIGINAL.load(Ordering::Acquire))
    };

    original(kind, count, app)
}

pub struct SystemBadge;

impl Hook for SystemBadge {
    fn id(&self) -> &'static str {
        "system-badge"
    }

    fn summary(&self) -> &'static str {
        "keeps the unread badge off the taskbar icon (No System Badge)"
    }

    fn locate(&self, image: &MainImage) -> Located {
        badge_decision(image)
    }

    unsafe fn install(&self, target: *mut u8) -> Result<InlineHook, HookError> {
        let installed = unsafe {
            InlineHook::install_with(target, decision_detour as *const u8, |trampoline| {
                DECISION_ORIGINAL.store(trampoline as usize, Ordering::Release);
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
    const DECISION_AT: usize = 0x40;
    const CALL_AT: usize = 0x200;
    const LEA_AT: usize = 0x400;
    const TEXT_AT: usize = 0x10;
    const SLOT_AT: usize = 0x100;
    const PATH: &str = "/opt/phoenix/bin/discord-phoenix";

    const DECISION: [u8; 46] = [
        0x55, 0x41, 0x57, 0x41, 0x56, 0x53, 0x48, 0x83, 0xec, 0x48, 0x89, 0xf3, 0x89, 0xfd, 0x4c,
        0x8d, 0x74, 0x24, 0x08, 0x4c, 0x89, 0xf7, 0x48, 0x89, 0xd6, 0xff, 0x15, 0x00, 0x00, 0x00,
        0x00, 0x45, 0x31, 0xff, 0x41, 0x80, 0x7e, 0x32, 0x00, 0x44, 0x0f, 0x45, 0xfd, 0x83, 0xfd,
        0x01,
    ];
    const CALL: [u8; 9] = [0x89, 0xc7, 0x89, 0xd6, 0x4c, 0x89, 0xf2, 0xff, 0x15];

    fn put(buffer: &mut [u8], at: usize, bytes: &[u8]) {
        buffer[at..at + bytes.len()].copy_from_slice(bytes);
    }

    fn relative(from_next: usize, to: usize) -> [u8; 4] {
        (to.wrapping_sub(from_next) as i32).to_le_bytes()
    }

    fn image_over(memory: &mut [u8], decision: &[u8]) -> MainImage {
        let code = memory.as_ptr() as usize;
        let data = code + CODE_LEN;
        let text = data + TEXT_AT;
        let slot = (data + SLOT_AT).next_multiple_of(WORD);
        let call = code + CALL_AT;
        let lea = code + LEA_AT;

        put(memory, DECISION_AT, decision);
        put(memory, CALL_AT, &CALL);
        put(
            memory,
            CALL_AT + CALL.len(),
            &relative(call + CALL_END_AT, slot),
        );
        put(memory, CALL_AT + CALL_END_AT, &[0x89, 0xc5, 0x89, 0xd3]);
        put(memory, LEA_AT, &[0x48, 0x8d, 0x0d]);
        put(memory, LEA_AT + 3, &relative(lea + 7, text));
        put(memory, CODE_LEN + TEXT_AT, COUNT_VISIBLE);
        put(memory, slot - code, &(code + DECISION_AT).to_le_bytes());

        let maps = format!(
            "{code:x}-{data:x} r-xp 0 00:00 1  {PATH}\n{data:x}-{end:x} r--p 0 00:00 1  {PATH}\n",
            end = data + CODE_LEN,
        );

        MainImage::from_maps(PathBuf::from(PATH), &maps).unwrap()
    }

    #[test]
    fn finds_the_decision_the_launcher_entry_asks() {
        let mut memory = vec![0x90_u8; CODE_LEN * 2];

        let image = image_over(&mut memory, &DECISION);
        let code = memory.as_ptr() as usize;

        assert_eq!(badge_decision(&image), Located::At(code + DECISION_AT));
    }

    #[test]
    fn a_callee_of_another_shape_is_not_taken() {
        let mut memory = vec![0x90_u8; CODE_LEN * 2];
        let mut other = DECISION;

        other[other.len() - 1] = 0x02;

        let image = image_over(&mut memory, &other);

        assert_eq!(badge_decision(&image), Located::NotFound);
    }
}
