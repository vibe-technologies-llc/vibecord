use std::{
    ffi::c_void,
    panic::catch_unwind,
    sync::atomic::{AtomicUsize, Ordering},
};

use vibecord_control::known::no_call_disconnect;

use super::{kits::Kits, plugin_switches};
use crate::{
    hook::{HookError, InlineHook},
    image::{Located, MainImage},
    registry::{Found, Hook},
    scan::Pattern,
};

const TIMEOUT_MESSAGE: &[u8] = b"BOT_CALL_IDLE_DISCONNECT_2";
const DECISION_CALL: &str = "48 89 e7 31 f6 e8 ? ? ? ? 48 83 f8 01 0f 85 ? ? ? ? 49 89 d6";
const CALL_OFFSET: usize = 5;
const CALL_LEN: usize = 5;
const SEARCH_BACK: usize = 0x200;
const DECISION_ENTRY: &str = "41 57 41 56 41 54 53 48 83 ec ? 49 89 fe 48 89 74 24 ? \
                              48 89 54 24 ? 48 8d 15";

static ORIGINAL: AtomicUsize = AtomicUsize::new(0);

#[repr(C)]
struct IdleCall {
    present: u64,
    channel: u64,
}

type DecisionFn = extern "C" fn(*const c_void, u64, u64) -> IdleCall;

fn call_target(site: usize, code: &[u8]) -> Option<usize> {
    let [0xe8, displacement @ ..] = code else {
        return None;
    };

    let displacement = i32::from_le_bytes(displacement.try_into().ok()?);

    (site + CALL_LEN).checked_add_signed(displacement as isize)
}

fn timeout_decision(image: &MainImage) -> Located {
    let (Ok(call), Ok(entry)) = (
        DECISION_CALL.parse::<Pattern>(),
        DECISION_ENTRY.parse::<Pattern>(),
    ) else {
        return Located::NotFound;
    };

    let mut sites: Vec<_> = image
        .lea_references(&image.find_data(TIMEOUT_MESSAGE))
        .into_iter()
        .filter_map(|reference| image.code_before(reference, SEARCH_BACK))
        .flat_map(|(start, code)| {
            call.find_all(code)
                .into_iter()
                .map(move |offset| start + offset + CALL_OFFSET)
        })
        .filter(|&site| {
            image
                .code(site, CALL_LEN)
                .and_then(|code| call_target(site, code))
                .is_some_and(|target| image.starts_shaped(&entry, target))
        })
        .collect();

    sites.sort_unstable();
    sites.dedup();

    match sites.as_slice() {
        [] => Located::NotFound,
        [site] => Located::At(*site),
        _ => Located::Ambiguous,
    }
}

extern "C" fn idle_call(context: *const c_void, channel_filter: u64, channel: u64) -> IdleCall {
    if catch_unwind(|| plugin_switches::is_on(no_call_disconnect::ID)).unwrap_or(false) {
        return IdleCall {
            present: 0,
            channel: 0,
        };
    }

    let original =
        unsafe { std::mem::transmute::<usize, DecisionFn>(ORIGINAL.load(Ordering::Acquire)) };

    original(context, channel_filter, channel)
}

pub struct NoCallDisconnect;

impl Hook for NoCallDisconnect {
    fn id(&self) -> &'static str {
        no_call_disconnect::ID
    }

    fn summary(&self) -> &'static str {
        "keeps solo calls connected past the idle timeout"
    }

    fn locate(&self, image: &MainImage, _kits: &Kits, _found: &mut Found) -> Located {
        timeout_decision(image)
    }

    unsafe fn install(
        &self,
        target: *mut u8,
        _kits: &Kits,
        _found: &Found,
    ) -> Result<InlineHook, HookError> {
        let site = target as usize;
        let code = unsafe { std::slice::from_raw_parts(target, CALL_LEN) };

        let original = call_target(site, code).ok_or(HookError::Unresolved { ip: site as u64 })?;

        ORIGINAL.store(original, Ordering::Release);

        unsafe { InlineHook::redirect_direct_call(target, idle_call as *const u8) }
    }
}
