use std::{
    ffi::c_void,
    panic::catch_unwind,
    sync::{
        OnceLock,
        atomic::{AtomicBool, AtomicU16, AtomicUsize, Ordering},
    },
};

use iced_x86::{Decoder, DecoderOptions, Instruction, Mnemonic, OpKind, Register};

use super::settings_view::{self, ViewKit};
use crate::{
    hook::{HookError, InlineHook},
    image::{Located, MainImage},
    registry::Hook,
    scan::Pattern,
};

const TITLE_ANCHOR_KEY: &[u8] = b"DESKTOP_PHOENIX_DEV";
const TITLE_PROLOGUE: &str = "53 48 83 ec 20 48 89 fb 40 0f b6 c6 48 8d 0d";
const TITLE_TABLE_DISPLACEMENT: usize = 15;
const TITLE_TABLE_NEXT_IP: usize = 19;
const TITLE_SEARCH_WINDOW: usize = 0x2000;
const ARM_DECODE_LIMIT: usize = 12;
const TAIL_DECODE_LIMIT: usize = 4;
const PROVIDER_DECODE_LIMIT: usize = 3;
const MAX_PAGES: usize = 256;

const DISPATCH_ANCHOR: &[u8] = b"phoenix-switch-loading";
const DISPATCH_JUMP: &str = "41 0f b6 ? ? ? 00 00 48 8d 0d ? ? ? ? 48 63 04 81 48 01 c8";
const DISPATCH_TABLE_DISPLACEMENT: usize = 11;
const DISPATCH_TABLE_NEXT_IP: usize = 15;
const DISPATCH_SEARCH_WINDOW: usize = 0x3000;
const DISPATCH_ARM_SPREAD: usize = 0x8000;

const VISIBILITY_FILTER: &str = "41 56 53 50 4c 8b 37 49 8b 3e 0f b6 1e 89 de e8 ? ? ? ? 84 c0 74 ? \
     49 8b 46 08 0f b7 48 04 0f b6 50 06 c1 e2 10 09 ca 48 c1 e2 20 8b 30 48 09 d6 89 df 48 83 c4 08 \
     5b 41 5e ff 25";

pub const TITLE_KEY: &str = "VIBECORD_SETTINGS";
pub const TITLE_TEXT: &str = "vibecord";
const TITLE_KEY_HASH: u64 = 0x7669_6265_636f_7264;
const BORROWED_DEFAULT_TAG: u64 = 1;

pub const CANDIDATE_KEYS: [&[u8]; CANDIDATES] = [b"DESKTOP_PHOENIX_DEV", b"POGGERMODE"];
const CANDIDATES: usize = 2;
const NO_PAGE: u16 = u16::MAX;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProviderCall {
    pub site: usize,
    pub getter: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Candidate {
    pub page: u8,
    pub provider: ProviderCall,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SettingsPages {
    pub title: usize,
    pub translate: usize,
    pub candidates: [Option<Candidate>; CANDIDATES],
    pub view: Option<ViewKit>,
}

static RESOLVED: OnceLock<Option<SettingsPages>> = OnceLock::new();
static TITLE_ORIGINAL: AtomicUsize = AtomicUsize::new(0);
static VISIBLE_ORIGINAL: AtomicUsize = AtomicUsize::new(0);
static BORROWED: AtomicU16 = AtomicU16::new(NO_PAGE);
static BODY_READY: [AtomicBool; CANDIDATES] = [const { AtomicBool::new(false) }; CANDIDATES];
static BODY_ORIGINAL: [AtomicUsize; CANDIDATES] = [const { AtomicUsize::new(0) }; CANDIDATES];

pub fn settings_pages(image: &MainImage) -> Option<SettingsPages> {
    *RESOLVED.get_or_init(|| resolve(image))
}

fn resolved() -> Option<SettingsPages> {
    RESOLVED.get().copied().flatten()
}

pub fn borrowed_page() -> Option<u8> {
    u8::try_from(BORROWED.load(Ordering::Acquire)).ok()
}

fn resolve(image: &MainImage) -> Option<SettingsPages> {
    let (title, translate) = resolve_title(image)?;
    let table = dispatch_table(image);

    let candidates = CANDIDATE_KEYS.map(|key| {
        let page = candidate_page(image, title, key)?;
        let provider = provider_call(image, table?, page)?;

        Some(Candidate { page, provider })
    });
    let view = table
        .and_then(|table| settings_view::resolve(image, &dispatch_arms(image, table), translate));

    Some(SettingsPages {
        title,
        translate,
        candidates,
        view,
    })
}

fn dispatch_arms(image: &MainImage, table: usize) -> Vec<usize> {
    let Some(first) = table_target(image, table, 0) else {
        return Vec::new();
    };

    (0..MAX_PAGES)
        .map_while(|index| {
            let arm = table_target(image, table, index)?;

            (image.is_code(arm) && arm.abs_diff(first) < DISPATCH_ARM_SPREAD).then_some(arm)
        })
        .collect()
}

fn resolve_title(image: &MainImage) -> Option<(usize, usize)> {
    let keys = image.find_data(TITLE_ANCHOR_KEY);
    let [site] = image.lea_references(&keys)[..] else {
        return None;
    };

    let title = title_start(image, site)?;
    let translate = translate_call(image, site)?;

    Some((title, translate))
}

fn title_start(image: &MainImage, site: usize) -> Option<usize> {
    let prologue: Pattern = TITLE_PROLOGUE.parse().ok()?;

    let (from, window) = image.code_before(site, TITLE_SEARCH_WINDOW)?;

    prologue.find_all(window).last().map(|offset| from + offset)
}

fn candidate_page(image: &MainImage, title: usize, key: &[u8]) -> Option<u8> {
    let keys = image.find_data(key);
    let inside = title..title + 2 * TITLE_SEARCH_WINDOW;

    let sites: Vec<usize> = image
        .lea_references(&keys)
        .into_iter()
        .filter(|site| inside.contains(site))
        .collect();
    let [site] = sites[..] else {
        return None;
    };

    arm_index(image, title, site)
}

fn read_i32(image: &MainImage, address: usize) -> Option<i32> {
    let bytes = image.readable(address, 4)?;

    Some(i32::from_le_bytes(bytes.try_into().ok()?))
}

fn read_usize(image: &MainImage, address: usize) -> Option<usize> {
    let bytes = image.readable(address, 8)?;

    Some(u64::from_le_bytes(bytes.try_into().ok()?) as usize)
}

fn table_target(image: &MainImage, table: usize, index: usize) -> Option<usize> {
    let entry = read_i32(image, table + index * 4)?;

    Some(table.wrapping_add_signed(entry as isize))
}

fn arm_index(image: &MainImage, title: usize, site: usize) -> Option<u8> {
    let displacement = read_i32(image, title + TITLE_TABLE_DISPLACEMENT)?;
    let table = (title + TITLE_TABLE_NEXT_IP).wrapping_add_signed(displacement as isize);

    let arms = (0..MAX_PAGES)
        .map_while(|index| {
            let arm = table_target(image, table, index)?;

            (arm > title && arm < site + TITLE_SEARCH_WINDOW).then_some(arm)
        })
        .collect::<Vec<_>>();

    let (index, _) = arms
        .iter()
        .enumerate()
        .filter(|(_, arm)| **arm <= site)
        .max_by_key(|(_, arm)| **arm)?;

    u8::try_from(index).ok()
}

fn dispatch_table(image: &MainImage) -> Option<usize> {
    let anchors = image.find_data(DISPATCH_ANCHOR);
    let [site] = image.lea_references(&anchors)[..] else {
        return None;
    };

    let jump: Pattern = DISPATCH_JUMP.parse().ok()?;
    let (from, window) = image.code_before(site, DISPATCH_SEARCH_WINDOW)?;

    let [offset] = jump.find_all(window)[..] else {
        return None;
    };

    let at = from + offset;
    let displacement = read_i32(image, at + DISPATCH_TABLE_DISPLACEMENT)?;

    Some((at + DISPATCH_TABLE_NEXT_IP).wrapping_add_signed(displacement as isize))
}

fn provider_call(image: &MainImage, table: usize, page: u8) -> Option<ProviderCall> {
    let arm = table_target(image, table, usize::from(page))?;

    decode(image, arm, PROVIDER_DECODE_LIMIT)
        .iter()
        .find(|instruction| {
            instruction.mnemonic() == Mnemonic::Call && instruction.is_ip_rel_memory_operand()
        })
        .and_then(|call| {
            let getter = read_usize(image, call.ip_rel_memory_address() as usize)?;

            image.is_code(getter).then_some(ProviderCall {
                site: call.ip() as usize,
                getter,
            })
        })
}

fn decode(image: &MainImage, at: usize, limit: usize) -> Vec<Instruction> {
    let Some(code) = image.code(at, 15 * limit).or_else(|| image.code(at, 15)) else {
        return Vec::new();
    };

    Decoder::with_ip(64, code, at as u64, DecoderOptions::NONE)
        .into_iter()
        .take(limit)
        .collect()
}

fn translate_call(image: &MainImage, site: usize) -> Option<usize> {
    let arm = decode(image, site, ARM_DECODE_LIMIT);

    let hash_at = arm.iter().position(|instruction| {
        instruction.mnemonic() == Mnemonic::Mov
            && instruction.op0_register() == Register::RCX
            && instruction.op1_kind() == OpKind::Immediate64
    })?;
    let after = arm.get(hash_at + 1)?;

    let tail = if after.mnemonic() == Mnemonic::Jmp && after.op0_kind() == OpKind::NearBranch64 {
        after.near_branch64() as usize
    } else {
        after.ip() as usize
    };

    decode(image, tail, TAIL_DECODE_LIMIT)
        .iter()
        .find(|instruction| {
            instruction.mnemonic() == Mnemonic::Call && instruction.is_ip_rel_memory_operand()
        })
        .and_then(|call| read_usize(image, call.ip_rel_memory_address() as usize))
        .filter(|target| image.is_code(*target))
}

#[repr(C)]
struct MessageDefault {
    text: *const u8,
    len: usize,
    tag: u64,
    reserved: u64,
}

#[repr(C)]
struct Provider {
    data: usize,
    build: usize,
}

type TitleFn = extern "C" fn(*mut c_void, u8) -> *mut c_void;
type TranslateFn =
    extern "C" fn(*mut c_void, *const u8, usize, u64, *const MessageDefault) -> *mut c_void;
type VisibleFn = extern "C" fn(*const c_void, *const u8) -> bool;
type ProviderFn = extern "C" fn(*mut c_void) -> Provider;

extern "C" fn title_detour(out: *mut c_void, page: u8) -> *mut c_void {
    if borrowed_page() == Some(page)
        && let Some(pages) = resolved()
    {
        let translate: TranslateFn =
            unsafe { std::mem::transmute::<usize, TranslateFn>(pages.translate) };
        let default = MessageDefault {
            text: TITLE_TEXT.as_ptr(),
            len: TITLE_TEXT.len(),
            tag: BORROWED_DEFAULT_TAG,
            reserved: 0,
        };

        return translate(
            out,
            TITLE_KEY.as_ptr(),
            TITLE_KEY.len(),
            TITLE_KEY_HASH,
            &default,
        );
    }

    let original: TitleFn =
        unsafe { std::mem::transmute::<usize, TitleFn>(TITLE_ORIGINAL.load(Ordering::Acquire)) };

    original(out, page)
}

fn original_visible(filter: *const c_void, page: u8) -> bool {
    let original: VisibleFn = unsafe {
        std::mem::transmute::<usize, VisibleFn>(VISIBLE_ORIGINAL.load(Ordering::Acquire))
    };

    original(filter, &page)
}

pub fn choose_borrowed(
    candidates: &[Option<u8>; CANDIDATES],
    mut shown_by_phoenix: impl FnMut(u8) -> bool,
) -> Option<u8> {
    candidates
        .iter()
        .flatten()
        .copied()
        .find(|page| !shown_by_phoenix(*page))
}

fn ready_candidates(pages: &SettingsPages) -> [Option<u8>; CANDIDATES] {
    std::array::from_fn(|index| {
        pages.candidates[index]
            .filter(|_| BODY_READY[index].load(Ordering::Acquire))
            .map(|candidate| candidate.page)
    })
}

extern "C" fn visible_detour(filter: *const c_void, page: *const u8) -> bool {
    let page = unsafe { *page };

    let Some(pages) = resolved() else {
        return original_visible(filter, page);
    };
    let candidates = ready_candidates(&pages);

    if !candidates.contains(&Some(page)) {
        return original_visible(filter, page);
    }

    let searching = catch_unwind(settings_view::searching).unwrap_or(false);
    let kept = borrowed_page().filter(|current| searching && candidates.contains(&Some(*current)));
    let borrowed = kept
        .or_else(|| choose_borrowed(&candidates, |candidate| original_visible(filter, candidate)));

    BORROWED.store(borrowed.map_or(NO_PAGE, u16::from), Ordering::Release);

    if borrowed == Some(page) {
        return catch_unwind(settings_view::search_lists_vibecord).unwrap_or(true);
    }

    original_visible(filter, page)
}

extern "C" fn body_detour<const INDEX: usize>(cx: *mut c_void) -> Provider {
    let ours = resolved()
        .and_then(|pages| pages.candidates[INDEX])
        .is_some_and(|candidate| borrowed_page() == Some(candidate.page));

    if ours {
        let (data, build) = settings_view::provider().unwrap_or((0, 0));

        return Provider { data, build };
    }

    let original: ProviderFn = unsafe {
        std::mem::transmute::<usize, ProviderFn>(BODY_ORIGINAL[INDEX].load(Ordering::Acquire))
    };

    original(cx)
}

pub struct SettingsTitle;

impl Hook for SettingsTitle {
    fn id(&self) -> &'static str {
        "settings-title"
    }

    fn summary(&self) -> &'static str {
        "names the settings page vibecord borrows \"vibecord\""
    }

    fn locate(&self, image: &MainImage) -> Located {
        settings_pages(image).map_or(Located::NotFound, |pages| Located::At(pages.title))
    }

    unsafe fn install(&self, target: *mut u8) -> Result<InlineHook, HookError> {
        unsafe {
            InlineHook::install_with(target, title_detour as *const u8, |trampoline| {
                TITLE_ORIGINAL.store(trampoline as usize, Ordering::Release);
            })
        }
    }
}

pub struct SettingsBody<const INDEX: usize>;

impl<const INDEX: usize> Hook for SettingsBody<INDEX> {
    fn id(&self) -> &'static str {
        ["settings-body-phoenix-dev", "settings-body-party-mode"][INDEX]
    }

    fn summary(&self) -> &'static str {
        [
            "draws vibecord's plugin list on Phoenix Dev's page when vibecord borrows it",
            "draws vibecord's plugin list on Party Mode's page when vibecord borrows it",
        ][INDEX]
    }

    fn locate(&self, image: &MainImage) -> Located {
        settings_pages(image)
            .filter(|pages| pages.view.is_some())
            .and_then(|pages| pages.candidates[INDEX])
            .map_or(Located::NotFound, |candidate| {
                Located::At(candidate.provider.site)
            })
    }

    unsafe fn install(&self, target: *mut u8) -> Result<InlineHook, HookError> {
        let Some((candidate, view)) =
            resolved().and_then(|pages| Some((pages.candidates[INDEX]?, pages.view?)))
        else {
            return Err(HookError::Unresolved { ip: target as u64 });
        };

        settings_view::install_kit(view);

        BODY_ORIGINAL[INDEX].store(candidate.provider.getter, Ordering::Release);

        let installed =
            unsafe { InlineHook::redirect_call(target, body_detour::<INDEX> as *const u8) }?;

        BODY_READY[INDEX].store(true, Ordering::Release);

        Ok(installed)
    }
}

pub struct SettingsSidebarEntry;

impl Hook for SettingsSidebarEntry {
    fn id(&self) -> &'static str {
        "settings-sidebar-entry"
    }

    fn summary(&self) -> &'static str {
        "shows the vibecord page in the settings sidebar"
    }

    fn locate(&self, image: &MainImage) -> Located {
        let ready = BODY_READY.iter().any(|ready| ready.load(Ordering::Acquire));

        if settings_pages(image).is_none() || !ready {
            return Located::NotFound;
        }

        match VISIBILITY_FILTER.parse() {
            Ok(pattern) => image.locate(&pattern),
            Err(_) => Located::NotFound,
        }
    }

    unsafe fn install(&self, target: *mut u8) -> Result<InlineHook, HookError> {
        unsafe {
            InlineHook::install_with(target, visible_detour as *const u8, |trampoline| {
                VISIBLE_ORIGINAL.store(trampoline as usize, Ordering::Release);
            })
        }
    }
}

pub struct SettingsSearch;

impl Hook for SettingsSearch {
    fn id(&self) -> &'static str {
        "settings-search"
    }

    fn summary(&self) -> &'static str {
        "filters the vibecord page by the settings search"
    }

    fn locate(&self, image: &MainImage) -> Located {
        let ready = BODY_READY.iter().any(|ready| ready.load(Ordering::Acquire));

        settings_pages(image)
            .filter(|_| ready)
            .and_then(|pages| pages.view?.search)
            .map_or(Located::NotFound, |search| Located::At(search.function))
    }

    unsafe fn install(&self, target: *mut u8) -> Result<InlineHook, HookError> {
        unsafe { settings_view::install_search(target) }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    const CODE_LEN: usize = 0x200;
    const ARM_ONE: usize = 0x60;
    const KEY_SITE: usize = ARM_ONE + 7;
    const TAIL: usize = 0x100;
    const TRANSLATE: usize = 0x180;
    const KEY_AT: usize = 0x10;
    const TABLE_AT: usize = 0x40;
    const SLOT_AT: usize = 0x80;
    const PATH: &str = "/opt/phoenix/bin/discord-phoenix";

    fn rel32(from_next: usize, to: usize) -> [u8; 4] {
        (to.wrapping_sub(from_next) as i32).to_le_bytes()
    }

    fn put(buffer: &mut [u8], at: usize, bytes: &[u8]) {
        buffer[at..at + bytes.len()].copy_from_slice(bytes);
    }

    fn image_over(memory: &[u8]) -> MainImage {
        let code = memory.as_ptr() as usize;
        let data = code + CODE_LEN;
        let maps = format!(
            "{code:x}-{data:x} r-xp 0 00:00 1  {PATH}\n{data:x}-{end:x} r--p 0 00:00 1  {PATH}\n",
            end = data + CODE_LEN,
        );

        MainImage::from_maps(PathBuf::from(PATH), &maps).unwrap()
    }

    fn fake_title(memory: &mut [u8]) -> MainImage {
        let code = memory.as_ptr() as usize;
        let data = code + CODE_LEN;
        let table = data + TABLE_AT;

        let mut prologue = vec![
            0x53, 0x48, 0x83, 0xec, 0x20, 0x48, 0x89, 0xfb, 0x40, 0x0f, 0xb6, 0xc6, 0x48, 0x8d,
            0x0d,
        ];

        prologue.extend(rel32(code + TITLE_TABLE_NEXT_IP, table));
        prologue.extend([0x48, 0x63, 0x04, 0x81, 0x48, 0x01, 0xc8, 0xff, 0xe0]);
        put(memory, 0, &prologue);
        put(memory, 0x40, &[0xc3]);

        let mut arm = vec![0x48, 0x8d, 0x05, 0, 0, 0, 0, 0x48, 0x8d, 0x35];

        arm.extend(rel32(code + KEY_SITE + 7, data + KEY_AT));
        arm.extend([0x6a, 0x13, 0x5a, 0x48, 0xb9]);
        arm.extend(0x5b94_b531_ae6f_bb0b_u64.to_le_bytes());
        arm.push(0xe9);

        let jump_next = code + ARM_ONE + arm.len() + 4;

        arm.extend(rel32(jump_next, code + TAIL));
        put(memory, ARM_ONE, &arm);

        let mut tail = vec![0x48, 0x89, 0xdf, 0xff, 0x15];

        tail.extend(rel32(code + TAIL + 9, data + SLOT_AT));
        put(memory, TAIL, &tail);
        put(memory, TRANSLATE, &[0xc3]);

        put(memory, CODE_LEN + KEY_AT, TITLE_ANCHOR_KEY);
        for (index, arm) in [0x40, ARM_ONE].into_iter().enumerate() {
            put(
                memory,
                CODE_LEN + TABLE_AT + index * 4,
                &rel32(table, code + arm),
            );
        }
        put(memory, CODE_LEN + TABLE_AT + 8, &i32::MAX.to_le_bytes());
        put(
            memory,
            CODE_LEN + SLOT_AT,
            &((code + TRANSLATE) as u64).to_le_bytes(),
        );

        image_over(memory)
    }

    #[test]
    fn resolves_the_title_function_and_a_candidate_page() {
        let mut memory = vec![0x90_u8; CODE_LEN * 2];

        let image = fake_title(&mut memory);
        let code = memory.as_ptr() as usize;

        let (title, translate) = resolve_title(&image).unwrap();

        assert_eq!((title, translate), (code, code + TRANSLATE));
        assert_eq!(candidate_page(&image, title, TITLE_ANCHOR_KEY), Some(1));
        assert_eq!(candidate_page(&image, title, b"POGGERMODE"), None);
    }

    #[test]
    fn a_missing_key_resolves_to_nothing() {
        let mut memory = vec![0x90_u8; CODE_LEN * 2];

        let image = fake_title(&mut memory);

        memory[CODE_LEN + KEY_AT] = b'X';

        assert_eq!(resolve_title(&image), None);
    }

    #[test]
    fn finds_the_provider_call_of_a_dispatcher_arm() {
        let mut memory = vec![0x90_u8; CODE_LEN * 2];

        let code = memory.as_ptr() as usize;
        let data = code + CODE_LEN;
        let table = data + TABLE_AT;
        let arm = code + 0x40;

        let mut call = vec![0x48, 0x8b, 0x7c, 0x24, 0x10, 0xff, 0x15];

        call.extend(rel32(arm + call.len() + 4, data + SLOT_AT));
        put(&mut memory, 0x40, &call);
        put(&mut memory, 0x100, &[0xc3]);
        put(&mut memory, CODE_LEN + TABLE_AT + 4, &rel32(table, arm));
        put(
            &mut memory,
            CODE_LEN + SLOT_AT,
            &((code + 0x100) as u64).to_le_bytes(),
        );

        let image = image_over(&memory);

        let found = provider_call(&image, table, 1).unwrap();

        assert_eq!(
            found,
            ProviderCall {
                site: arm + 5,
                getter: code + 0x100,
            }
        );
    }

    #[test]
    fn borrows_the_first_candidate_phoenix_hides() {
        let candidates = [Some(25), Some(13)];

        assert_eq!(choose_borrowed(&candidates, |_| false), Some(25));
        assert_eq!(choose_borrowed(&candidates, |page| page == 25), Some(13));
        assert_eq!(choose_borrowed(&candidates, |_| true), None);
        assert_eq!(choose_borrowed(&[None, Some(13)], |_| false), Some(13));
    }
}
