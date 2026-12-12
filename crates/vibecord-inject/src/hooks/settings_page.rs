use std::{
    ffi::c_void,
    panic::catch_unwind,
    sync::{
        OnceLock,
        atomic::{AtomicBool, AtomicU8, AtomicU16, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use iced_x86::{Decoder, DecoderOptions, Instruction, Mnemonic, OpKind, Register};
use parking_lot::Mutex;

use super::{
    page_model::Role,
    settings_view::{self, ViewKit},
};
use crate::{
    hook::{HookError, InlineHook, abs_jmp},
    image::{Located, MainImage},
    patch::ExecBuffer,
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

const BORROWED_DEFAULT_TAG: u64 = 1;

pub const CANDIDATE_KEYS: [&[u8]; CANDIDATES] = [b"DESKTOP_PHOENIX_DEV", b"POGGERMODE"];
const CANDIDATES: usize = 2;
const STAFF_PAGES: usize = 2;
const PLUGINS_BODY: usize = 0;
const NO_PAGE: u16 = u16::MAX;

const STAFF_SECTION_KEY: &[u8] = b"USER_SETTINGS_STAFF_ONLY_SECTION";
const OTHER_SECTION_KEY: &[u8] = b"USER_SETTINGS_UTILITY_SECTION";
pub const SECTION_KEY: &str = "VIBECORD_SECTION";
pub const SECTION_TEXT: &str = "vibecord";
const SECTION_ENTRY_LEN: usize = 0x40;
const ENTRY_KEY_AT: usize = 0x08;
const ENTRY_KEY_LEN_AT: usize = 0x10;
const ENTRY_DEFAULT_AT: usize = 0x18;
const ENTRY_DEFAULT_LEN_AT: usize = 0x20;
const ENTRY_HASH_AT: usize = 0x28;
const ENTRY_PAGES_AT: usize = 0x30;
const ENTRY_PAGES_LEN_AT: usize = 0x38;
const MOST_SECTION_PAGES: usize = 32;
const DECIDE_EVERY: Duration = Duration::from_millis(250);
const ARM_ENTRY: usize = 4;
const STUB_STRIDE: usize = 32;
const REL_JMP: u8 = 0xe9;
const REL_JMP_LEN: usize = 5;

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
pub struct SectionTable {
    pub staff: usize,
    pub other: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SettingsPages {
    pub title: usize,
    pub translate: usize,
    pub candidates: [Option<Candidate>; CANDIDATES],
    pub dispatch: Option<usize>,
    pub sections: Option<SectionTable>,
    pub view: Option<ViewKit>,
}

struct ArmPatch {
    table: usize,
    entries: Vec<(u8, i32, i32)>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SectionLayout {
    pub pages: [u8; 3],
    pub staff: Vec<u8>,
    pub other: Vec<u8>,
    pub other_without: Vec<u8>,
}

struct SectionState {
    table: SectionTable,
    arms: ArmPatch,
    layout: SectionLayout,
    section_pages: &'static [u8],
    other_pages: &'static [u8],
    staff_entry: [usize; 8],
    other_entry: [usize; 8],
    decided: Option<Instant>,
}

static RESOLVED: OnceLock<Option<SettingsPages>> = OnceLock::new();
static TITLE_ORIGINAL: AtomicUsize = AtomicUsize::new(0);
static VISIBLE_ORIGINAL: AtomicUsize = AtomicUsize::new(0);
static BORROWED: AtomicU16 = AtomicU16::new(NO_PAGE);
static BODY_READY: [AtomicBool; CANDIDATES] = [const { AtomicBool::new(false) }; CANDIDATES];
static BODY_ORIGINAL: [AtomicUsize; CANDIDATES] = [const { AtomicUsize::new(0) }; CANDIDATES];
static SECTION: Mutex<Option<SectionState>> = Mutex::new(None);
static ARMS: Mutex<Option<ArmPatch>> = Mutex::new(None);
static OPENED_PAGE: AtomicU8 = AtomicU8::new(u8::MAX);
static SECTION_PAGES: OnceLock<[u8; 3]> = OnceLock::new();
static SECTION_ON: AtomicBool = AtomicBool::new(false);

pub fn settings_pages(image: &MainImage) -> Option<SettingsPages> {
    *RESOLVED.get_or_init(|| resolve(image))
}

fn resolved() -> Option<SettingsPages> {
    RESOLVED.get().copied().flatten()
}

pub fn borrowed_page() -> Option<u8> {
    u8::try_from(BORROWED.load(Ordering::Acquire)).ok()
}

pub fn role_of(page: u8) -> Option<Role> {
    if SECTION_ON.load(Ordering::Acquire) {
        let pages = SECTION_PAGES.get()?;
        let index = pages
            .iter()
            .position(|section_page| *section_page == page)?;

        return Role::SECTION.get(index).copied();
    }

    (borrowed_page() == Some(page)).then_some(Role::Combined)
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
    let sections = section_table(image);

    Some(SettingsPages {
        title,
        translate,
        candidates,
        dispatch: table,
        sections,
        view,
    })
}

fn section_entry(image: &MainImage, key: &[u8]) -> Option<usize> {
    let mut entries: Vec<usize> = image
        .find_data(key)
        .into_iter()
        .flat_map(|text| image.words_within(text..text + 1))
        .filter_map(|word| word.checked_sub(ENTRY_KEY_AT))
        .filter(|&entry| {
            read_usize(image, entry + ENTRY_KEY_LEN_AT) == Some(key.len())
                && section_pages_in(image, entry).is_some_and(|pages| !pages.is_empty())
        })
        .collect();

    entries.sort_unstable();
    entries.dedup();

    match entries[..] {
        [entry] => Some(entry),
        _ => None,
    }
}

fn section_pages_in(image: &MainImage, entry: usize) -> Option<&'static [u8]> {
    let pages = read_usize(image, entry + ENTRY_PAGES_AT)?;
    let len = read_usize(image, entry + ENTRY_PAGES_LEN_AT)?;

    if len > MOST_SECTION_PAGES {
        return None;
    }

    let bytes = image.readable(pages, len)?;

    bytes
        .iter()
        .all(|page| usize::from(*page) < MOST_SECTION_PAGES)
        .then_some(bytes)
}

fn section_table(image: &MainImage) -> Option<SectionTable> {
    let staff = section_entry(image, STAFF_SECTION_KEY)?;
    let other = section_entry(image, OTHER_SECTION_KEY)?;

    (other == staff + SECTION_ENTRY_LEN).then_some(SectionTable { staff, other })
}

fn planned_layout(pages: &SettingsPages) -> Option<SectionLayout> {
    let table = pages.sections?;
    let plugins = pages.candidates[PLUGINS_BODY]?;

    let staff_entry = read_entry(table.staff);
    let other_entry = read_entry(table.other);
    let staff = unsafe { std::slice::from_raw_parts(staff_entry[6] as *const u8, staff_entry[7]) };
    let other = unsafe { std::slice::from_raw_parts(other_entry[6] as *const u8, other_entry[7]) };

    let [first, second, ..] = *staff else {
        return None;
    };

    Some(section_layout(plugins.page, [first, second], staff, other))
}

pub fn arm_stub(marker: usize, page: u8, stub: usize, target: usize) -> Vec<u8> {
    let mut code = vec![0x50, 0x48, 0xb8];

    code.extend((marker as u64).to_le_bytes());
    code.extend([0xc6, 0x00, page, 0x58]);

    let from = stub + code.len() + REL_JMP_LEN;

    match i32::try_from(target as i64 - from as i64) {
        Ok(displacement) => {
            code.push(REL_JMP);
            code.extend(displacement.to_le_bytes());
        }
        Err(_) => code.extend(abs_jmp(target as u64)),
    }

    code
}

fn arm_entry(table: usize, page: u8) -> *mut i32 {
    (table + usize::from(page) * ARM_ENTRY) as *mut i32
}

pub fn section_layout(
    plugins_page: u8,
    borrowed: [u8; STAFF_PAGES],
    staff: &[u8],
    other: &[u8],
) -> SectionLayout {
    let pages = [plugins_page, borrowed[0], borrowed[1]];

    SectionLayout {
        pages,
        staff: staff.to_vec(),
        other: other.to_vec(),
        other_without: other
            .iter()
            .copied()
            .filter(|page| !pages.contains(page))
            .collect(),
    }
}

pub fn section_wanted(
    layout: &SectionLayout,
    mut shown_by_phoenix: impl FnMut(u8) -> bool,
) -> bool {
    !layout
        .staff
        .iter()
        .chain(&layout.pages)
        .any(|page| shown_by_phoenix(*page))
}

fn entry_word(entry: usize, at: usize) -> *mut usize {
    (entry + at) as *mut usize
}

fn write_text(entry: usize, at: usize, len_at: usize, text: usize, len: usize) {
    unsafe {
        let old = entry_word(entry, len_at).read_volatile();

        entry_word(entry, len_at).write_volatile(old.min(len));
        entry_word(entry, at).write_volatile(text);
        entry_word(entry, len_at).write_volatile(len);
    }
}

fn write_entry(entry: usize, words: &[usize; 8]) {
    write_text(entry, ENTRY_KEY_AT, ENTRY_KEY_LEN_AT, words[1], words[2]);
    write_text(
        entry,
        ENTRY_DEFAULT_AT,
        ENTRY_DEFAULT_LEN_AT,
        words[3],
        words[4],
    );
    unsafe { entry_word(entry, ENTRY_HASH_AT).write_volatile(words[5]) };
    write_text(
        entry,
        ENTRY_PAGES_AT,
        ENTRY_PAGES_LEN_AT,
        words[6],
        words[7],
    );
}

fn read_entry(entry: usize) -> [usize; 8] {
    std::array::from_fn(|index| unsafe { (entry as *const usize).add(index).read_volatile() })
}

fn route_arms(arms: &ArmPatch, on: bool) {
    for (page, original, stub) in &arms.entries {
        let entry = if on { *stub } else { *original };

        unsafe { arm_entry(arms.table, *page).write_volatile(entry) };
    }
}

fn show_section(state: &SectionState, on: bool) {
    if SECTION_ON.load(Ordering::Acquire) == on {
        return;
    }

    if !on {
        route_arms(&state.arms, false);
    }

    if on {
        let mut staff = state.staff_entry;
        let mut other = state.other_entry;

        staff[1] = SECTION_KEY.as_ptr() as usize;
        staff[2] = SECTION_KEY.len();
        staff[3] = SECTION_TEXT.as_ptr() as usize;
        staff[4] = SECTION_TEXT.len();
        staff[5] = settings_view::message_hash(SECTION_KEY) as usize;
        staff[6] = state.section_pages.as_ptr() as usize;
        staff[7] = state.section_pages.len();
        other[6] = state.other_pages.as_ptr() as usize;
        other[7] = state.other_pages.len();

        write_entry(state.table.staff, &staff);
        write_entry(state.table.other, &other);
        route_arms(&state.arms, true);
    } else {
        write_entry(state.table.staff, &state.staff_entry);
        write_entry(state.table.other, &state.other_entry);
    }

    SECTION_ON.store(on, Ordering::Release);
}

fn decide_section(filter: *const c_void) {
    let mut section = SECTION.lock();

    let Some(state) = section.as_mut() else {
        return;
    };

    let searching = catch_unwind(settings_view::searching).unwrap_or(false);
    let recent = state
        .decided
        .is_some_and(|decided| decided.elapsed() < DECIDE_EVERY);

    if searching || recent {
        return;
    }

    let wanted = section_wanted(&state.layout, |page| original_visible(filter, page));

    state.decided = Some(Instant::now());
    show_section(state, wanted);
}

fn section_row_visible(role: Role) -> bool {
    if role.lists_plugins() {
        return catch_unwind(settings_view::search_lists_vibecord).unwrap_or(true);
    }

    let query = catch_unwind(settings_view::query).unwrap_or_default();

    role.matches_by_name(&query)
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
    if let Some(role) = role_of(page)
        && let Some(pages) = resolved()
    {
        let translate: TranslateFn =
            unsafe { std::mem::transmute::<usize, TranslateFn>(pages.translate) };
        let (key, text) = (role.title_key(), role.title());
        let default = MessageDefault {
            text: text.as_ptr(),
            len: text.len(),
            tag: BORROWED_DEFAULT_TAG,
            reserved: 0,
        };

        return translate(
            out,
            key.as_ptr(),
            key.len(),
            settings_view::message_hash(key),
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

    decide_section(filter);

    if SECTION_ON.load(Ordering::Acquire) {
        return match role_of(page) {
            Some(role) => section_row_visible(role),
            None => original_visible(filter, page),
        };
    }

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
    let opened = OPENED_PAGE.load(Ordering::Acquire);
    let role = resolved()
        .and_then(|pages| pages.candidates[INDEX])
        .and_then(|candidate| {
            let section_body = INDEX == PLUGINS_BODY && SECTION_ON.load(Ordering::Acquire);

            role_of(if section_body { opened } else { candidate.page })
        });

    if let Some(role) = role {
        let (data, build) = settings_view::provider(role).unwrap_or((0, 0));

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
            "draws vibecord's pages on Phoenix Dev's page when vibecord borrows it",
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

pub struct SettingsSectionArms;

impl Hook for SettingsSectionArms {
    fn id(&self) -> &'static str {
        "settings-section-arms"
    }

    fn summary(&self) -> &'static str {
        "draws vibecord's Plugins, Themes and About pages through the page body vibecord already \
         draws into"
    }

    fn locate(&self, image: &MainImage) -> Located {
        let found = settings_pages(image)
            .filter(|pages| {
                BODY_READY[PLUGINS_BODY].load(Ordering::Acquire) && planned_layout(pages).is_some()
            })
            .and_then(|pages| pages.dispatch);

        found.map_or(Located::NotFound, Located::At)
    }

    unsafe fn install(&self, target: *mut u8) -> Result<InlineHook, HookError> {
        let unresolved = HookError::Unresolved { ip: target as u64 };
        let table = target as usize;

        let Some(layout) = resolved().as_ref().and_then(planned_layout) else {
            return Err(unresolved);
        };
        let Some(arm) = table_target_live(table, layout.pages[0]) else {
            return Err(unresolved);
        };

        let mut buffer = ExecBuffer::reserve_near(table, STUB_STRIDE * layout.pages.len())?;

        let base = buffer.as_ptr() as usize;
        let marker = OPENED_PAGE.as_ptr() as usize;

        let mut code = Vec::new();
        let mut entries = Vec::new();

        for (index, page) in layout.pages.iter().enumerate() {
            let stub = base + index * STUB_STRIDE;
            let mut bytes = arm_stub(marker, *page, stub, arm);

            bytes.resize(STUB_STRIDE, 0xcc);
            code.extend(bytes);

            let Ok(relative) = i32::try_from(stub as i64 - table as i64) else {
                return Err(HookError::SlotOutOfReach { ip: table as u64 });
            };
            let original = unsafe { arm_entry(table, *page).read_volatile() };

            entries.push((*page, original, relative));
        }

        buffer.seal(&code)?;

        let first = layout.pages.iter().min().copied().unwrap_or(0);
        let last = layout.pages.iter().max().copied().unwrap_or(0);

        let span = (usize::from(last) - usize::from(first) + 1) * ARM_ENTRY;

        let installed =
            unsafe { InlineHook::keep_data(arm_entry(table, first).cast::<u8>(), span) }?;

        std::mem::forget(buffer);
        *ARMS.lock() = Some(ArmPatch { table, entries });

        Ok(installed)
    }
}

fn table_target_live(table: usize, page: u8) -> Option<usize> {
    let entry = unsafe { arm_entry(table, page).read_volatile() };

    Some(table.wrapping_add_signed(entry as isize))
}

pub struct SettingsSection;

impl Hook for SettingsSection {
    fn id(&self) -> &'static str {
        "settings-section"
    }

    fn summary(&self) -> &'static str {
        "turns the hidden Staff Only section of the settings sidebar into vibecord's Plugins, \
         Themes and About"
    }

    fn locate(&self, image: &MainImage) -> Located {
        let found = settings_pages(image)
            .filter(|_| ARMS.lock().is_some())
            .and_then(|pages| pages.sections);

        found.map_or(Located::NotFound, |sections| Located::At(sections.staff))
    }

    unsafe fn install(&self, target: *mut u8) -> Result<InlineHook, HookError> {
        let unresolved = HookError::Unresolved { ip: target as u64 };

        let Some(pages) = resolved() else {
            return Err(unresolved);
        };
        let (Some(table), Some(layout), Some(arms)) =
            (pages.sections, planned_layout(&pages), ARMS.lock().take())
        else {
            return Err(unresolved);
        };

        let staff_entry = read_entry(table.staff);
        let other_entry = read_entry(table.other);

        let installed = unsafe { InlineHook::keep_data(target, 2 * SECTION_ENTRY_LEN) }?;

        let section_pages: &'static [u8] = Box::leak(Box::new(layout.pages));
        let other_pages: &'static [u8] = layout.other_without.clone().leak();

        let _ = SECTION_PAGES.set(layout.pages);

        *SECTION.lock() = Some(SectionState {
            table,
            arms,
            layout,
            section_pages,
            other_pages,
            staff_entry,
            other_entry,
            decided: None,
        });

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

    fn section_image(memory: &mut [u8], other_gap: usize) -> MainImage {
        let data = memory.as_ptr() as usize + CODE_LEN;
        let staff_key = data + 0x10;
        let other_key = data + 0x40;
        let pages = data + 0x70;
        let staff = (data + 0x80).next_multiple_of(8);
        let other = staff + other_gap;

        put(memory, CODE_LEN + 0x10, STAFF_SECTION_KEY);
        put(memory, CODE_LEN + 0x40, OTHER_SECTION_KEY);
        put(memory, CODE_LEN + 0x70, &[22, 23, 24, 17, 25]);

        let entry = |key: usize, key_len: usize, pages: usize, len: usize| {
            [0, key, key_len, 0, 0, 0, pages, len]
                .into_iter()
                .flat_map(|word: usize| word.to_le_bytes())
                .collect::<Vec<u8>>()
        };
        let base = memory.as_ptr() as usize;

        put(
            memory,
            staff - base,
            &entry(staff_key, STAFF_SECTION_KEY.len(), pages, 3),
        );
        put(
            memory,
            other - base,
            &entry(other_key, OTHER_SECTION_KEY.len(), pages + 3, 2),
        );

        image_over(memory)
    }

    #[test]
    fn finds_the_staff_and_other_sections_side_by_side() {
        let mut memory = vec![0x90_u8; CODE_LEN * 2];

        let image = section_image(&mut memory, SECTION_ENTRY_LEN);
        let staff = (memory.as_ptr() as usize + CODE_LEN + 0x80).next_multiple_of(8);

        assert_eq!(
            section_table(&image),
            Some(SectionTable {
                staff,
                other: staff + SECTION_ENTRY_LEN,
            })
        );
        assert_eq!(section_pages_in(&image, staff), Some(&[22, 23, 24][..]));
    }

    #[test]
    fn sections_that_are_not_neighbours_are_refused() {
        let mut memory = vec![0x90_u8; CODE_LEN * 2];

        let image = section_image(&mut memory, 2 * SECTION_ENTRY_LEN);

        assert_eq!(section_table(&image), None);
    }

    #[test]
    fn the_section_takes_phoenix_dev_out_of_other() {
        let layout = section_layout(25, [23, 24], &[22, 23, 24], &[17, 25]);

        assert_eq!(layout.pages, [25, 23, 24]);
        assert_eq!(layout.other_without, [17]);
        assert!(section_wanted(&layout, |_| false));
        assert!(!section_wanted(&layout, |page| page == 22));
        assert!(!section_wanted(&layout, |page| page == 25));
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
