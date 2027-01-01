pub mod own_page;

use std::{
    collections::{BTreeSet, VecDeque},
    ffi::c_void,
    panic::catch_unwind,
    sync::{
        OnceLock,
        atomic::{AtomicBool, AtomicU8, AtomicU16, Ordering},
    },
    time::{Duration, Instant},
};

use iced_x86::{Decoder, DecoderOptions, Instruction, MemorySize, Mnemonic, OpKind, Register};
use parking_lot::Mutex;

use self::own_page::OwnPage;
use super::{
    asm::{self, decode_following, read_word},
    ffi::{Original, function},
    kits::{KitId, Kits},
    page_model::Role,
    plugin_switches, settings_icon,
    settings_view::{self, ViewKit},
    update_watch,
};
#[cfg(windows)]
use crate::scan::Pattern;
use crate::{
    hook::{HookError, InlineHook, abs_jmp},
    image::{Located, MainImage},
    parts::Part,
    patch::ExecBuffer,
    registry::{Found, Hook, HookName, Need},
};

const TITLE_ANCHOR_KEY: &[u8] = b"DESKTOP_PHOENIX_DEV";
const ARM_DECODE_LIMIT: usize = 12;
const TAIL_DECODE_LIMIT: usize = 4;
#[cfg(unix)]
const PROVIDER_DECODE_LIMIT: usize = 3;
#[cfg(windows)]
const PROVIDER_DECODE_LIMIT: usize = 12;
const MAX_PAGES: usize = 256;

const DISPATCH_FALLBACKS: [&[u8]; 4] = [
    b"family-center-loading",
    b"accessibility-loading",
    b"overlay-loading",
    b"billing-loading",
];

const USER_SETTINGS_FRAME: &[u8] = b"discord_desktop_user_settings_view::view::UserSettingsFrame";
const SIDEBAR_NATIVE_ID: &[u8] = b"us-sidebar-native";
const FRAME_CALL_DEPTH: usize = 8;
const FRAME_WALK_LIMIT: usize = 4096;
const FRAME_WRAPPER_MAX_LEN: usize = 0x400;
const HOSTED_ARG_LOOKBACK: usize = 6;

#[cfg(unix)]
const VISIBILITY_FILTER: &str =
    "41 56 53 50 4c 8b 37 49 8b 3e 0f b6 1e 89 de e8 ? ? ? ? 84 c0 74 ? 49 8b 46 08";
#[cfg(windows)]
const SIDEBAR_SOURCE: &[u8] = b"src/nav/settings/user/host/sidebar.rs";
#[cfg(windows)]
const VISIBILITY_FILTER_WIN64_ANCHOR: &str = "56 57 53 48 83 ec 20 48 8b 39 48 8b 07 8a 1a 48 8b 30 48 8b 48 08 e8 ? ? ? ? 49 89 d1 48 89 f1";

const BORROWED_DEFAULT_TAG: u64 = 1;

pub const CANDIDATE_KEYS: [&[u8]; CANDIDATES] = [b"DESKTOP_PHOENIX_DEV", b"POGGERMODE"];
const CANDIDATES: usize = 2;
pub const SPARE_KEYS: [&[u8]; SPARES] = [b"PHOENIX", b"USER_SETTINGS_PROFILES", b"POGGERMODE"];
const SPARES: usize = 3;
const STAFF_SLOTS: usize = 2;
const SECTION_ROWS: usize = 3;
const PLUGINS_BODY: usize = 0;
const NO_PAGE: u16 = u16::MAX;

const STAFF_SECTION_KEY: &[u8] = b"USER_SETTINGS_STAFF_ONLY_SECTION";
const OTHER_SECTION_KEY: &[u8] = b"USER_SETTINGS_UTILITY_SECTION";
pub const SECTION_KEY: &str = "VIBECORD_SECTION";
pub const SECTION_TEXT: &str = "vibecord";
const SECTION_ENTRY_LEN: usize = 0x40;
const ENTRY_FLAG_AT: usize = 0x00;
const ENTRY_KEY_AT: usize = 0x08;
const ENTRY_KEY_LEN_AT: usize = 0x10;
const ENTRY_DEFAULT_AT: usize = 0x18;
const ENTRY_DEFAULT_LEN_AT: usize = 0x20;
const ENTRY_HASH_AT: usize = 0x28;
const ENTRY_PAGES_AT: usize = 0x30;
const ENTRY_PAGES_LEN_AT: usize = 0x38;
const MOST_SECTION_PAGES: usize = 32;
const MOST_SECTIONS: usize = 8;
const MOST_KEY_LEN: usize = 64;
const ENTRY_WORDS: usize = 8;
const HEADING_WORDS: std::ops::Range<usize> = 0..6;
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
    pub first: usize,
    pub staff: usize,
    pub other: usize,
}

impl SectionTable {
    fn entries(self) -> impl Iterator<Item = usize> {
        (self.first..=self.other).step_by(SECTION_ENTRY_LEN)
    }

    fn bytes(self) -> usize {
        self.other + SECTION_ENTRY_LEN - self.first
    }

    fn staff_index(self) -> usize {
        (self.staff - self.first) / SECTION_ENTRY_LEN
    }

    fn other_index(self) -> usize {
        (self.other - self.first) / SECTION_ENTRY_LEN
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PageSet(u32);

impl PageSet {
    pub fn contains(self, page: u8) -> bool {
        1_u32
            .checked_shl(u32::from(page))
            .is_some_and(|bit| self.0 & bit != 0)
    }
}

impl FromIterator<u8> for PageSet {
    fn from_iter<T: IntoIterator<Item = u8>>(pages: T) -> Self {
        Self(
            pages
                .into_iter()
                .filter_map(|page| 1_u32.checked_shl(u32::from(page)))
                .fold(0, |set, bit| set | bit),
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SettingsPages {
    pub title: usize,
    pub translate: usize,
    pub candidate_pages: [Option<u8>; CANDIDATES],
    pub candidates: [Option<Candidate>; CANDIDATES],
    pub spares: [Option<u8>; SPARES],
    pub dispatch: Option<usize>,
    pub own_arms: PageSet,
    pub dispatch_pages: PageSet,
    pub own_page: Option<OwnPage>,
    pub sections: Option<SectionTable>,
    pub view: Option<ViewKit>,
}

impl SettingsPages {
    fn is_spare_candidate_sharing_its_arm(&self, index: usize) -> bool {
        index != PLUGINS_BODY
            && self.dispatch.is_some()
            && self.candidate_pages[index].is_some_and(|page| !self.own_arms.contains(page))
    }

    fn phoenix_dev_is_hosted(&self) -> bool {
        self.candidate_pages[PLUGINS_BODY]
            .is_some_and(|page| shares_its_arm(page, self.own_arms, self.dispatch_pages))
    }

    fn plugins_page(&self) -> Option<u8> {
        let borrowed = self.candidates[PLUGINS_BODY].map(|candidate| candidate.page);
        let own = self
            .own_page
            .and_then(|_| self.candidate_pages[PLUGINS_BODY]);

        borrowed.or(own)
    }

    pub fn has_hosted_pages(&self) -> bool {
        self.dispatch.is_some() && self.own_arms != self.dispatch_pages
    }

    fn own_page_candidates(&self, hosted_routed: bool) -> [Option<u8>; CANDIDATES] {
        let eligible = self.eligible_pages(hosted_routed);

        self.candidate_pages
            .map(|page| page.filter(|page| eligible.contains(*page)))
    }

    pub fn eligible_pages(&self, hosted_routed: bool) -> PageSet {
        if hosted_routed {
            self.dispatch_pages
        } else {
            self.own_arms
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HostedPageArg {
    ByPointer,
    ByValue,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct HostedCheck {
    site: usize,
    callee: usize,
    arg: HostedPageArg,
}

struct ArmPatch {
    table: usize,
    entries: Vec<(u8, i32, i32)>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SectionPlan {
    pub slots: Vec<u8>,
    pub staff_below: bool,
}

type EntryWords = [usize; ENTRY_WORDS];
type Slices = Vec<&'static [u8]>;

struct SectionState {
    table: SectionTable,
    arms: Option<ArmPatch>,
    preference: Vec<u8>,
    originals: Vec<EntryWords>,
    pages: Vec<Vec<u8>>,
    laid_out: Vec<(Vec<u8>, Slices)>,
    plan: Option<SectionPlan>,
    decided: Option<Instant>,
}

static RESOLVED: OnceLock<SettingsPages> = OnceLock::new();
static TITLE_ORIGINAL: Original<TitleFn> = Original::new();
static VISIBLE_ORIGINAL: Original<VisibleFn> = Original::new();
static BORROWED: AtomicU16 = AtomicU16::new(NO_PAGE);
static BODY_READY: [AtomicBool; CANDIDATES] = [const { AtomicBool::new(false) }; CANDIDATES];
#[cfg(unix)]
static BODY_ORIGINAL: [Original<ProviderFn>; CANDIDATES] = [const { Original::new() }; CANDIDATES];
static HOSTED_ROUTE_READY: AtomicBool = AtomicBool::new(false);
static HOSTED_BY_PTR_ORIGINAL: Original<HostedByPtrFn> = Original::new();
static HOSTED_BY_VAL_ORIGINAL: Original<HostedByValFn> = Original::new();
static SECTION: Mutex<Option<SectionState>> = Mutex::new(None);
static ARMS: Mutex<Option<ArmPatch>> = Mutex::new(None);
static OPENED_PAGE: AtomicU8 = AtomicU8::new(u8::MAX);
static SLOTS: [AtomicU8; SECTION_ROWS] = [const { AtomicU8::new(u8::MAX) }; SECTION_ROWS];
static SECTION_ON: AtomicBool = AtomicBool::new(false);

pub fn publish(pages: SettingsPages) {
    let _ = RESOLVED.set(pages);
}

fn resolved() -> Option<SettingsPages> {
    RESOLVED.get().copied()
}

pub fn borrowed_page() -> Option<u8> {
    u8::try_from(BORROWED.load(Ordering::Acquire)).ok()
}

pub fn role_of(page: u8) -> Option<Role> {
    if SECTION_ON.load(Ordering::Acquire) {
        let index = SLOTS
            .iter()
            .position(|slot| slot.load(Ordering::Acquire) == page)?;

        let rows = SLOTS
            .iter()
            .filter(|slot| slot.load(Ordering::Acquire) != u8::MAX)
            .count();

        return Role::section(rows).get(index).copied();
    }

    (borrowed_page() == Some(page)).then_some(Role::Combined)
}

pub fn resolve(image: &MainImage) -> Option<SettingsPages> {
    let (title, translate) = resolve_title(image).part("title, translate")?;
    let table = dispatch_table(image).part("dispatch table");

    let arms = table
        .map(|table| dispatch_arms(image, table))
        .unwrap_or_default();
    let own_arms = pages_with_an_arm_of_their_own(&arms);
    let dispatch_pages: PageSet = (0_u8..).take(arms.len()).collect();

    let candidate_pages =
        CANDIDATE_KEYS.map(|key| candidate_page(image, title, key).part("candidates"));
    let own_page = candidate_pages[PLUGINS_BODY]
        .filter(|page| shares_its_arm(*page, own_arms, dispatch_pages))
        .and_then(|page| own_page::resolve(image, table?, arms[usize::from(page)]));
    let candidates = candidate_pages.map(|page| {
        let page = page.filter(|page| own_arms.contains(*page))?;
        let provider = provider_call(image, table?, page).part("provider")?;

        Some(Candidate { page, provider })
    });
    let view = settings_view::resolve(image, translate).part("view");
    let spares = SPARE_KEYS.map(|key| candidate_page(image, title, key));
    let sections = table
        .and_then(|table| section_table_near(image, table))
        .part("sections");

    Some(SettingsPages {
        title,
        translate,
        candidate_pages,
        candidates,
        spares,
        dispatch: table,
        own_arms,
        dispatch_pages,
        own_page,
        sections,
        view,
    })
}

fn section_entries(image: &MainImage, key: &[u8]) -> Vec<usize> {
    let mut entries: Vec<usize> = image
        .find_data(key)
        .into_iter()
        .flat_map(|text| image.words_within(text..text + 1))
        .filter_map(|word| word.checked_sub(ENTRY_KEY_AT))
        .filter(|&entry| {
            read_word(image, entry + ENTRY_KEY_LEN_AT) == Some(key.len())
                && section_pages_in(image, entry).is_some_and(|pages| !pages.is_empty())
        })
        .collect();

    entries.sort_unstable();
    entries.dedup();

    entries
}

fn section_pages_in(image: &MainImage, entry: usize) -> Option<&'static [u8]> {
    let pages = read_word(image, entry + ENTRY_PAGES_AT)?;
    let len = read_word(image, entry + ENTRY_PAGES_LEN_AT)?;

    if len > MOST_SECTION_PAGES {
        return None;
    }

    let bytes = image.readable(pages, len)?;

    bytes
        .iter()
        .all(|page| usize::from(*page) < MOST_SECTION_PAGES)
        .then_some(bytes)
}

fn is_section_entry(image: &MainImage, entry: usize) -> bool {
    let key = read_word(image, entry + ENTRY_KEY_AT);
    let len = read_word(image, entry + ENTRY_KEY_LEN_AT);

    let key_text = key
        .zip(len)
        .filter(|(_, len)| (1..=MOST_KEY_LEN).contains(len))
        .and_then(|(key, len)| image.readable(key, len));
    let is_key = key_text.is_some_and(|text| {
        text.iter()
            .all(|byte| byte.is_ascii_uppercase() || *byte == b'_')
    });

    is_key && section_pages_in(image, entry).is_some_and(|pages| !pages.is_empty())
}

fn section_tables(image: &MainImage) -> Vec<SectionTable> {
    let staff = section_entries(image, STAFF_SECTION_KEY);
    let other = section_entries(image, OTHER_SECTION_KEY);

    staff
        .into_iter()
        .filter(|staff| other.contains(&(*staff + SECTION_ENTRY_LEN)))
        .map(|staff| section_table_from_staff(image, staff))
        .collect()
}

fn section_table_from_staff(image: &MainImage, staff: usize) -> SectionTable {
    let other = staff + SECTION_ENTRY_LEN;

    let mut first = staff;

    while staff - first < MOST_SECTIONS * SECTION_ENTRY_LEN
        && let Some(previous) = first.checked_sub(SECTION_ENTRY_LEN)
        && is_section_entry(image, previous)
    {
        first = previous;
    }

    SectionTable {
        first,
        staff,
        other,
    }
}

#[cfg(test)]
fn section_table(image: &MainImage) -> Option<SectionTable> {
    match section_tables(image)[..] {
        [table] => Some(table),
        _ => None,
    }
}

fn section_table_near(image: &MainImage, dispatch: usize) -> Option<SectionTable> {
    let mut tables = section_tables(image);

    tables.sort_by_key(|table| table.staff.abs_diff(dispatch));

    let first = *tables.first()?;
    let nearest = first.staff.abs_diff(dispatch);

    tables
        .get(1)
        .is_none_or(|second| second.staff.abs_diff(dispatch) != nearest)
        .then_some(first)
}

fn entry_pages(entry: usize) -> &'static [u8] {
    let words = read_entry(entry);

    unsafe { std::slice::from_raw_parts(words[6] as *const u8, words[7]) }
}

fn hosted_route_ready() -> bool {
    HOSTED_ROUTE_READY.load(Ordering::Acquire)
}

fn slot_preference(pages: &SettingsPages, hosted_routed: bool) -> Option<Vec<u8>> {
    let table = pages.sections?;
    let plugins_page = pages.plugins_page()?;

    let staff = entry_pages(table.staff);

    Some(preference_order(
        plugins_page,
        staff.get(..STAFF_SLOTS)?,
        &pages.spares,
        pages.eligible_pages(hosted_routed),
    ))
    .filter(|preference| !preference.is_empty())
}

pub fn preference_order(
    plugins_page: u8,
    staff: &[u8],
    spares: &[Option<u8>],
    eligible: PageSet,
) -> Vec<u8> {
    let mut order = Vec::new();

    for page in std::iter::once(plugins_page)
        .chain(staff.iter().copied())
        .chain(spares.iter().flatten().copied())
    {
        if eligible.contains(page) && !order.contains(&page) {
            order.push(page);
        }
    }

    order
}

pub fn plan_section(
    preference: &[u8],
    staff: &[u8],
    mut shown_by_phoenix: impl FnMut(u8) -> bool,
) -> Option<SectionPlan> {
    let slots: Vec<u8> = preference
        .iter()
        .copied()
        .filter(|page| !shown_by_phoenix(*page))
        .take(SECTION_ROWS)
        .collect();

    if slots.is_empty() {
        return None;
    }

    let staff_below = staff
        .iter()
        .any(|page| !slots.contains(page) && shown_by_phoenix(*page));

    Some(SectionPlan { slots, staff_below })
}

pub fn section_slices(
    pages: &[Vec<u8>],
    staff_index: usize,
    other_index: usize,
    slots: &[u8],
) -> Vec<Vec<u8>> {
    let without_slots = |list: &[u8]| -> Vec<u8> {
        list.iter()
            .copied()
            .filter(|page| !slots.contains(page))
            .collect()
    };

    pages
        .iter()
        .enumerate()
        .map(|(index, list)| match index {
            _ if index == staff_index => slots.to_vec(),

            _ if index == other_index => {
                let below = [&pages[staff_index][..], list].concat();

                without_slots(&below)
            }

            _ => without_slots(list),
        })
        .collect()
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

fn write_entry(entry: usize, words: &EntryWords) {
    unsafe { entry_word(entry, ENTRY_FLAG_AT).write_volatile(words[0]) };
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

fn read_entry(entry: usize) -> EntryWords {
    std::array::from_fn(|index| unsafe { (entry as *const usize).add(index).read_volatile() })
}

fn route_arms(arms: Option<&ArmPatch>, slots: &[u8]) {
    let Some(arms) = arms else {
        return;
    };

    for (page, original, stub) in &arms.entries {
        let entry = if slots.contains(page) {
            *stub
        } else {
            *original
        };

        unsafe { arm_entry(arms.table, *page).write_volatile(entry) };
    }
}

impl SectionState {
    fn slices_for(&mut self, slots: &[u8]) -> Slices {
        if let Some((_, slices)) = self.laid_out.iter().find(|(laid, _)| laid == slots) {
            return slices.clone();
        }

        let slices: Slices = section_slices(
            &self.pages,
            self.table.staff_index(),
            self.table.other_index(),
            slots,
        )
        .into_iter()
        .map(|list| -> &'static [u8] { list.leak() })
        .collect();

        self.laid_out.push((slots.to_vec(), slices.clone()));

        slices
    }

    fn entry_words(&self, index: usize, plan: &SectionPlan, slice: &[u8]) -> EntryWords {
        let mut words = self.originals[index];

        if index == self.table.staff_index() {
            words[1] = SECTION_KEY.as_ptr() as usize;
            words[2] = SECTION_KEY.len();
            words[3] = SECTION_TEXT.as_ptr() as usize;
            words[4] = SECTION_TEXT.len();
            words[5] = settings_view::message_hash(SECTION_KEY) as usize;
        }

        if index == self.table.other_index() && plan.staff_below {
            let staff = self.originals[self.table.staff_index()];

            words[HEADING_WORDS].copy_from_slice(&staff[HEADING_WORDS]);
        }

        words[6] = slice.as_ptr() as usize;
        words[7] = slice.len();

        words
    }

    fn apply(&mut self, plan: Option<SectionPlan>) {
        if self.plan == plan {
            return;
        }

        let Some(plan) = plan else {
            route_arms(self.arms.as_ref(), &[]);

            for (entry, words) in self.table.entries().zip(&self.originals) {
                write_entry(entry, words);
            }

            SECTION_ON.store(false, Ordering::Release);
            settings_icon::show_icons();
            self.plan = None;

            return;
        };

        let slices = self.slices_for(&plan.slots);

        for (index, slot) in SLOTS.iter().enumerate() {
            let page = plan.slots.get(index).copied().unwrap_or(u8::MAX);

            slot.store(page, Ordering::Release);
        }

        for (index, entry) in self.table.entries().enumerate() {
            let words = self.entry_words(index, &plan, slices[index]);

            write_entry(entry, &words);
        }

        route_arms(self.arms.as_ref(), &plan.slots);
        SECTION_ON.store(true, Ordering::Release);
        settings_icon::show_icons();
        self.plan = Some(plan);
    }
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

    let staff = &state.pages[state.table.staff_index()];
    let plan = plan_section(&state.preference, staff, |page| {
        original_visible(filter, page)
    });

    state.decided = Some(Instant::now());
    state.apply(plan);
}

fn section_row_visible(role: Role) -> bool {
    if role.lists_plugins() {
        return catch_unwind(settings_view::search_lists_vibecord).unwrap_or(true);
    }

    let query = catch_unwind(settings_view::query).unwrap_or_default();

    role.matches_by_name(&query)
}

fn resolve_title(image: &MainImage) -> Option<(usize, usize)> {
    let keys = image.find_data(TITLE_ANCHOR_KEY);
    let [site] = image.lea_references(&keys)[..] else {
        return None;
    };

    let title = image.function_at(site).part("title")?.start;
    let translate = translate_call(image, site).part("translate")?;

    Some((title, translate))
}

fn candidate_page(image: &MainImage, title: usize, key: &[u8]) -> Option<u8> {
    let keys = image.find_data(key);
    let inside = image.function_at(title)?;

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

fn arm_index(image: &MainImage, title: usize, site: usize) -> Option<u8> {
    let function = image.function_at(title)?;
    let table = asm::jump_tables(&image.function_code(title)?)
        .first()?
        .table;

    let arms = (0..MAX_PAGES)
        .map_while(|index| {
            let arm = asm::table_target(image, table, index)?;

            function.contains(&arm).then_some(arm)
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
    let fallbacks: Vec<usize> = DISPATCH_FALLBACKS
        .iter()
        .flat_map(|name| image.find_data(name))
        .collect();

    let functions: BTreeSet<usize> = image
        .lea_references(&fallbacks)
        .into_iter()
        .filter_map(|site| Some(image.function_at(site)?.start))
        .collect();

    let tables: Vec<usize> = functions
        .into_iter()
        .flat_map(|function| {
            let code = image.function_code(function).unwrap_or_default();

            asm::jump_tables(&code)
                .into_iter()
                .filter(|jump| loads_a_byte_before(&code, jump.at))
                .map(|jump| jump.table)
                .collect::<Vec<_>>()
        })
        .collect();

    match tables[..] {
        [table] => Some(table),
        _ => None,
    }
}

fn dispatch_arms(image: &MainImage, table: usize) -> Vec<usize> {
    let Some(function) =
        asm::table_target(image, table, 0).and_then(|first| image.function_at(first))
    else {
        return Vec::new();
    };

    (0..MOST_SECTION_PAGES)
        .map_while(|page| {
            asm::table_target(image, table, page).filter(|arm| function.contains(arm))
        })
        .collect()
}

fn shares_its_arm(page: u8, own_arms: PageSet, dispatch_pages: PageSet) -> bool {
    dispatch_pages.contains(page) && !own_arms.contains(page)
}

pub fn pages_with_an_arm_of_their_own(arms: &[usize]) -> PageSet {
    (0_u8..)
        .zip(arms)
        .filter(|(_, arm)| arms.iter().filter(|other| other == arm).count() == 1)
        .map(|(page, _)| page)
        .collect()
}

fn is_test_al(instruction: &Instruction) -> bool {
    instruction.mnemonic() == Mnemonic::Test
        && instruction.op0_kind() == OpKind::Register
        && instruction.op0_register() == Register::AL
        && instruction.op1_kind() == OpKind::Register
        && instruction.op1_register() == Register::AL
}

fn je_forward_target(instruction: &Instruction) -> Option<usize> {
    (instruction.mnemonic() == Mnemonic::Je)
        .then(|| instruction.near_branch_target() as usize)
        .filter(|&target| target > instruction.next_ip() as usize)
}

fn is_vtable_call(instruction: &Instruction) -> bool {
    instruction.mnemonic() == Mnemonic::Call
        && instruction.op0_kind() == OpKind::Memory
        && !instruction.is_ip_rel_memory_operand()
}

fn hosted_page_arg(before: &[Instruction]) -> Option<HostedPageArg> {
    let writes_byte_to_rsi = before.iter().any(|instruction| {
        instruction.mnemonic() == Mnemonic::Mov
            && instruction.op0_kind() == OpKind::Memory
            && instruction.memory_base() == Register::RSI
            && instruction.memory_index() == Register::None
            && instruction.memory_displacement64() == 0
            && instruction.memory_size() == MemorySize::UInt8
            && instruction.op1_kind() == OpKind::Register
    });
    let points_rsi_at_stack_byte = before.iter().enumerate().any(|(at, instruction)| {
        instruction.mnemonic() == Mnemonic::Lea
            && instruction.op0_kind() == OpKind::Register
            && instruction.op0_register() == Register::RSI
            && asm::offset_from(instruction, Register::RSP).is_some_and(|slot| {
                before[..at].iter().any(|store| {
                    store.mnemonic() == Mnemonic::Mov
                        && store.op0_kind() == OpKind::Memory
                        && store.memory_size() == MemorySize::UInt8
                        && store.op1_kind() == OpKind::Register
                        && asm::offset_from(store, Register::RSP) == Some(slot)
                })
            })
    });

    let by_pointer = writes_byte_to_rsi || points_rsi_at_stack_byte;

    let by_value = before.iter().any(|instruction| {
        instruction.mnemonic() == Mnemonic::Movzx
            && instruction.op0_kind() == OpKind::Register
            && instruction.op0_register() == Register::ESI
            && instruction.op1_kind() == OpKind::Memory
            && instruction.memory_size() == MemorySize::UInt8
    });

    match (by_pointer, by_value) {
        (true, false) => Some(HostedPageArg::ByPointer),
        (false, true) => Some(HostedPageArg::ByValue),
        _ => None,
    }
}

fn has_fallback_override_check(code: &[Instruction], from: usize, fallback: usize) -> bool {
    for index in from..code.len().saturating_sub(2) {
        if code[index].ip() as usize >= fallback {
            break;
        }

        if is_vtable_call(&code[index])
            && is_test_al(&code[index + 1])
            && je_forward_target(&code[index + 2]).is_some_and(|hosted| hosted > fallback)
        {
            return true;
        }
    }

    false
}

fn hosted_check_in(image: &MainImage, code: &[Instruction]) -> Option<HostedCheck> {
    let mut found = Vec::new();

    for index in 0..code.len().saturating_sub(2) {
        let Some(callee) = asm::slot_call_target(image, &code[index]) else {
            continue;
        };

        if !is_test_al(&code[index + 1]) {
            continue;
        }

        let Some(fallback) = je_forward_target(&code[index + 2]) else {
            continue;
        };

        if !has_fallback_override_check(code, index + 3, fallback) {
            continue;
        }

        let before = &code[index.saturating_sub(HOSTED_ARG_LOOKBACK)..index];

        let Some(arg) = hosted_page_arg(before) else {
            continue;
        };

        found.push(HostedCheck {
            site: code[index].ip() as usize,
            callee,
            arg,
        });
    }

    asm::only(found)
}

fn frame_render_body(image: &MainImage) -> Option<usize> {
    let sidebar_sites = image.lea_references(&image.find_data(SIDEBAR_NATIVE_ID));
    let sidebar_fns: BTreeSet<usize> = image
        .functions_holding(&sidebar_sites)
        .into_iter()
        .map(|bounds| bounds.start)
        .collect();

    if sidebar_fns.is_empty() {
        return None.part("the settings frame body");
    }

    let frame_names: Vec<usize> = image
        .find_data(USER_SETTINGS_FRAME)
        .into_iter()
        .filter(|&address| {
            !matches!(
                image.readable(address + USER_SETTINGS_FRAME.len(), 1),
                Some([b'<' | b'>'])
            )
        })
        .collect();
    let frame_roots: Vec<usize> = image
        .functions_holding(&image.lea_references(&frame_names))
        .into_iter()
        .map(|bounds| bounds.start)
        .collect();

    if frame_roots.is_empty() {
        return None.part("UserSettingsFrame");
    }

    let mut visited = BTreeSet::new();
    let mut frontier = VecDeque::new();
    let mut matched = Vec::new();

    for root in frame_roots {
        if visited.insert(root) {
            frontier.push_back((root, 0));
        }
    }

    while let Some((function, depth)) = frontier.pop_front() {
        if sidebar_fns.contains(&function) {
            matched.push(function);
            continue;
        }

        if depth >= FRAME_CALL_DEPTH || visited.len() >= FRAME_WALK_LIMIT {
            continue;
        }

        let Some(code) = image.function_code(function) else {
            continue;
        };

        for instruction in &code {
            let Some(callee) = asm::call_target(image, instruction) else {
                continue;
            };

            let small_enough = sidebar_fns.contains(&callee)
                || image
                    .function_at(callee)
                    .is_some_and(|bounds| bounds.end - bounds.start <= FRAME_WRAPPER_MAX_LEN);

            if small_enough && visited.len() < FRAME_WALK_LIMIT && visited.insert(callee) {
                frontier.push_back((callee, depth + 1));
            }
        }
    }

    asm::only(matched).part("the UserSettingsFrame render body")
}

fn locate_hosted_check(image: &MainImage) -> Option<HostedCheck> {
    let body = frame_render_body(image)?;
    let code = image
        .function_code(body)
        .part("the UserSettingsFrame render code")?;

    hosted_check_in(image, &code).part("the hosted page check")
}

fn loads_a_byte_before(code: &[Instruction], at: usize) -> bool {
    at.checked_sub(1)
        .and_then(|before| code.get(before))
        .is_some_and(|load| {
            load.mnemonic() == Mnemonic::Movzx
                && load.op1_kind() == OpKind::Memory
                && load.memory_size() == MemorySize::UInt8
        })
}

fn provider_call(image: &MainImage, table: usize, page: u8) -> Option<ProviderCall> {
    let arm = asm::table_target(image, table, usize::from(page))?;
    let instructions = decode(image, arm, PROVIDER_DECODE_LIMIT);

    #[cfg(unix)]
    let call = instructions.iter().find(|instruction| {
        instruction.mnemonic() == Mnemonic::Call && instruction.is_ip_rel_memory_operand()
    })?;
    #[cfg(windows)]
    let call = instructions
        .windows(2)
        .find_map(|pair| {
            let [original, call] = pair else { return None };
            let preserves_original = original.mnemonic() == Mnemonic::Mov
                && original.op0_kind() == OpKind::Register
                && original.op0_register() == Register::RAX
                && original.op1_kind() == OpKind::Register
                && original.op1_register() == Register::RDX;
            (preserves_original
                && call.mnemonic() == Mnemonic::Call
                && call.is_ip_rel_memory_operand())
            .then_some(call)
        })
        .or_else(|| {
            instructions.iter().find(|instruction| {
                instruction.mnemonic() == Mnemonic::Call
                    && instruction.is_ip_rel_memory_operand()
                    && read_word(image, instruction.ip_rel_memory_address() as usize)
                        .is_some_and(|target| image.is_code(target))
            })
        })?;

    #[cfg(unix)]
    let getter = read_word(image, call.ip_rel_memory_address() as usize)
        .filter(|target| image.is_code(*target))?;
    #[cfg(windows)]
    let getter = read_word(image, call.ip_rel_memory_address() as usize)
        .filter(|target| image.is_code(*target))
        .unwrap_or_default();

    Some(ProviderCall {
        site: call.ip() as usize,
        getter,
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
            && instruction.op0_register()
                == if cfg!(windows) {
                    Register::R9
                } else {
                    Register::RCX
                }
            && instruction.op1_kind() == OpKind::Immediate64
    })?;
    let after = arm.get(hash_at + 1)?;

    let tail = if after.mnemonic() == Mnemonic::Jmp && after.op0_kind() == OpKind::NearBranch64 {
        after.near_branch64() as usize
    } else {
        after.ip() as usize
    };

    decode_following(image, tail, TAIL_DECODE_LIMIT)
        .iter()
        .find(|instruction| instruction.mnemonic() == Mnemonic::Call)
        .and_then(|call| {
            if call.op0_kind() == OpKind::NearBranch64 {
                Some(call.near_branch64() as usize)
            } else if call.is_ip_rel_memory_operand() {
                read_word(image, call.ip_rel_memory_address() as usize)
            } else {
                None
            }
        })
        .filter(|target| image.is_code(*target))
}

#[repr(C)]
struct MessageDefault {
    text: *const u8,
    len: usize,
    tag: u64,
    reserved: u64,
}

#[cfg(unix)]
#[repr(C)]
struct Provider {
    data: usize,
    build: usize,
}

type TitleFn = extern "C" fn(*mut c_void, u8) -> *mut c_void;
type TranslateFn =
    extern "C" fn(*mut c_void, *const u8, usize, u64, *const MessageDefault) -> *mut c_void;
type VisibleFn = extern "C" fn(*const c_void, *const u8) -> bool;
#[cfg(unix)]
type ProviderFn = extern "C" fn(*mut c_void) -> Provider;
#[cfg(windows)]
type ProviderFn = extern "C" fn(*mut c_void) -> usize;
type HostedByPtrFn = extern "C-unwind" fn(*const c_void, *const u8) -> bool;
type HostedByValFn = extern "C-unwind" fn(*const c_void, u8) -> bool;

pub fn route_hosted_page(
    page: u8,
    role_of: impl Fn(u8) -> Option<Role>,
    phoenix_hosted: impl FnOnce() -> bool,
) -> bool {
    if role_of(page).is_some() {
        return false;
    }

    phoenix_hosted()
}

extern "C-unwind" fn hosted_by_ptr_detour(map: *const c_void, page: *const u8) -> bool {
    let original = HOSTED_BY_PTR_ORIGINAL.get();

    if page.is_null() {
        return original(map, page);
    }

    route_hosted_page(unsafe { *page }, role_of, || original(map, page))
}

extern "C-unwind" fn hosted_by_val_detour(frame: *const c_void, page: u8) -> bool {
    let original = HOSTED_BY_VAL_ORIGINAL.get();

    route_hosted_page(page, role_of, || original(frame, page))
}

extern "C" fn title_detour(out: *mut c_void, page: u8) -> *mut c_void {
    if let Some(role) = role_of(page)
        && let Some(pages) = resolved()
    {
        let translate = function::<TranslateFn>(pages.translate);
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

    let original = TITLE_ORIGINAL.get();

    original(out, page)
}

fn original_visible(filter: *const c_void, page: u8) -> bool {
    let original = VISIBLE_ORIGINAL.get();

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
    if own_page::is_installed() {
        return pages.own_page_candidates(hosted_route_ready());
    }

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

    let borrowed_before = BORROWED.swap(borrowed.map_or(NO_PAGE, u16::from), Ordering::AcqRel);

    if borrowed_before != BORROWED.load(Ordering::Acquire) {
        settings_icon::show_icons();
    }

    if borrowed == Some(page) {
        return catch_unwind(settings_view::search_lists_vibecord).unwrap_or(true);
    }

    original_visible(filter, page)
}

fn replacement_role<const INDEX: usize>() -> Option<Role> {
    let section_body = INDEX == PLUGINS_BODY && SECTION_ON.load(Ordering::Acquire);

    let opened = if section_body {
        OPENED_PAGE.swap(u8::MAX, Ordering::AcqRel)
    } else {
        u8::MAX
    };
    resolved()
        .and_then(|pages| pages.candidates[INDEX])
        .and_then(|candidate| role_of(if section_body { opened } else { candidate.page }))
}

#[cfg(unix)]
extern "C" fn body_detour<const INDEX: usize>(cx: *mut c_void) -> Provider {
    if let Some(role) = replacement_role::<INDEX>() {
        let (data, build) = settings_view::provider(role).unwrap_or((0, 0));

        return Provider { data, build };
    }

    let original = BODY_ORIGINAL[INDEX].get();

    original(cx)
}

#[cfg(windows)]
extern "C" fn body_detour<const INDEX: usize>(cx: *mut c_void, original: usize) -> usize {
    if let Some(role) = replacement_role::<INDEX>()
        && let Some(renderer) = settings_view::renderer(role)
    {
        return renderer;
    }

    let original: ProviderFn = unsafe { std::mem::transmute(original) };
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

    fn requires(&self) -> &'static [Need] {
        &[Need::Kit(KitId::SettingsPages)]
    }

    fn locate(&self, _image: &MainImage, kits: &Kits, _found: &mut Found) -> Located {
        kits.settings_pages
            .map_or(Located::NotFound, |pages| Located::At(pages.title))
    }

    unsafe fn install(
        &self,
        target: *mut u8,
        _kits: &Kits,
        _found: &Found,
    ) -> Result<InlineHook, HookError> {
        unsafe {
            InlineHook::install_with(target, title_detour as *const u8, |trampoline| {
                TITLE_ORIGINAL.set(trampoline as usize);
            })
        }
    }
}

pub struct SettingsBody<const INDEX: usize>;

impl<const INDEX: usize> Hook for SettingsBody<INDEX> {
    fn id(&self) -> &'static str {
        [HookName::BodyPhoenixDev, HookName::BodyPartyMode][INDEX].id()
    }

    fn name(&self) -> Option<HookName> {
        Some([HookName::BodyPhoenixDev, HookName::BodyPartyMode][INDEX])
    }

    fn summary(&self) -> &'static str {
        [
            "draws vibecord's pages on Phoenix Dev's page when vibecord borrows it",
            "draws vibecord's plugin list on Party Mode's page when vibecord borrows it",
        ][INDEX]
    }

    fn requires(&self) -> &'static [Need] {
        &[Need::Kit(KitId::SettingsPages), Need::Kit(KitId::View)]
    }

    fn locate(&self, _image: &MainImage, kits: &Kits, _found: &mut Found) -> Located {
        let Some(pages) = kits.settings_pages else {
            return Located::NotFound;
        };

        let is_drawn_by_own_page = INDEX == PLUGINS_BODY && pages.own_page.is_some();

        if is_drawn_by_own_page || pages.is_spare_candidate_sharing_its_arm(INDEX) {
            return Located::NotInThisBuild;
        }

        pages.candidates[INDEX].map_or(Located::NotFound, |candidate| {
            Located::At(candidate.provider.site)
        })
    }

    unsafe fn install(
        &self,
        target: *mut u8,
        _kits: &Kits,
        _found: &Found,
    ) -> Result<InlineHook, HookError> {
        let Some((candidate, view)) =
            resolved().and_then(|pages| Some((pages.candidates[INDEX]?, pages.view?)))
        else {
            return Err(HookError::Unresolved { ip: target as u64 });
        };

        if !settings_view::install_kit(view) {
            return Err(HookError::CallbackTargets { ip: target as u64 });
        }

        #[cfg(windows)]
        let _ = candidate;

        #[cfg(unix)]
        BODY_ORIGINAL[INDEX].set(candidate.provider.getter);

        let installed =
            unsafe { InlineHook::redirect_call(target, body_detour::<INDEX> as *const u8) }?;

        BODY_READY[INDEX].store(true, Ordering::Release);
        plugin_switches::refresh_in_background();
        update_watch::refresh_in_background();

        Ok(installed)
    }
}

pub struct SettingsHostedPages;

impl Hook for SettingsHostedPages {
    fn id(&self) -> &'static str {
        "settings-hosted-pages"
    }

    fn summary(&self) -> &'static str {
        "routes borrowed hosted settings pages through PageArea so vibecord can draw their body"
    }

    fn requires(&self) -> &'static [Need] {
        &[
            Need::Kit(KitId::SettingsPages),
            Need::AnyHook(&[HookName::BodyPhoenixDev, HookName::OwnPage]),
        ]
    }

    fn locate(&self, image: &MainImage, kits: &Kits, found: &mut Found) -> Located {
        let Some(pages) = kits.settings_pages else {
            return Located::NotFound;
        };

        if !pages.has_hosted_pages() {
            return Located::NotInThisBuild;
        }

        let Some(check) = locate_hosted_check(image) else {
            return Located::NotFound;
        };

        found.keep(check);

        Located::At(check.site)
    }

    unsafe fn install(
        &self,
        target: *mut u8,
        _kits: &Kits,
        found: &Found,
    ) -> Result<InlineHook, HookError> {
        let Some(&check) = found.get::<HostedCheck>() else {
            return Err(HookError::Unresolved { ip: target as u64 });
        };

        let installed = match check.arg {
            HostedPageArg::ByPointer => {
                HOSTED_BY_PTR_ORIGINAL.set(check.callee);

                unsafe { InlineHook::redirect_call(target, hosted_by_ptr_detour as *const u8) }?
            }

            HostedPageArg::ByValue => {
                HOSTED_BY_VAL_ORIGINAL.set(check.callee);

                unsafe { InlineHook::redirect_call(target, hosted_by_val_detour as *const u8) }?
            }
        };

        HOSTED_ROUTE_READY.store(true, Ordering::Release);

        Ok(installed)
    }
}

pub struct SettingsSectionArms;

impl Hook for SettingsSectionArms {
    fn id(&self) -> &'static str {
        HookName::SectionArms.id()
    }

    fn name(&self) -> Option<HookName> {
        Some(HookName::SectionArms)
    }

    fn summary(&self) -> &'static str {
        "draws vibecord's Plugins, Themes and About pages through Phoenix Dev's page body, on \
         whichever pages the section borrows"
    }

    fn requires(&self) -> &'static [Need] {
        &[
            Need::Kit(KitId::SettingsPages),
            Need::AnyHook(&[HookName::BodyPhoenixDev, HookName::OwnPage]),
        ]
    }

    fn locate(&self, _image: &MainImage, kits: &Kits, _found: &mut Found) -> Located {
        if kits
            .settings_pages
            .is_some_and(|pages| pages.own_page.is_some())
        {
            return Located::NotInThisBuild;
        }

        let found = kits
            .settings_pages
            .filter(|pages| slot_preference(pages, hosted_route_ready()).is_some())
            .and_then(|pages| pages.dispatch);

        found.map_or(Located::NotFound, Located::At)
    }

    unsafe fn install(
        &self,
        target: *mut u8,
        _kits: &Kits,
        _found: &Found,
    ) -> Result<InlineHook, HookError> {
        let unresolved = HookError::Unresolved { ip: target as u64 };
        let table = target as usize;

        let Some((preference, plugins)) = resolved().and_then(|pages| {
            Some((
                slot_preference(&pages, hosted_route_ready())?,
                pages.candidates[PLUGINS_BODY]?,
            ))
        }) else {
            return Err(unresolved);
        };
        let Some(arm) = table_target_live(table, plugins.page) else {
            return Err(unresolved);
        };

        let mut buffer = ExecBuffer::reserve_near(table, STUB_STRIDE * preference.len())?;

        let base = buffer.as_ptr() as usize;
        let marker = OPENED_PAGE.as_ptr() as usize;

        let mut code = Vec::new();
        let mut entries = Vec::new();

        for (index, page) in preference.iter().enumerate() {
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

        let first = preference.iter().min().copied().unwrap_or(0);
        let last = preference.iter().max().copied().unwrap_or(0);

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
        "turns the Staff Only section of the settings sidebar into vibecord's Plugins, Themes \
         and About, moving Staff Only below it when Phoenix shows staff pages"
    }

    fn requires(&self) -> &'static [Need] {
        &[
            Need::Kit(KitId::SettingsPages),
            Need::AnyHook(&[HookName::SectionArms, HookName::OwnPage]),
        ]
    }

    fn locate(&self, _image: &MainImage, kits: &Kits, _found: &mut Found) -> Located {
        let found = kits
            .settings_pages
            .filter(|pages| slot_preference(pages, hosted_route_ready()).is_some())
            .and_then(|pages| pages.sections);

        found.map_or(Located::NotFound, |sections| Located::At(sections.first))
    }

    unsafe fn install(
        &self,
        target: *mut u8,
        _kits: &Kits,
        _found: &Found,
    ) -> Result<InlineHook, HookError> {
        let unresolved = HookError::Unresolved { ip: target as u64 };

        let Some(pages) = resolved() else {
            return Err(unresolved);
        };
        let (Some(table), Some(preference)) = (
            pages.sections,
            slot_preference(&pages, hosted_route_ready()),
        ) else {
            return Err(unresolved);
        };
        let arms = ARMS.lock().take();

        if arms.is_none() && !own_page::is_installed() {
            return Err(unresolved);
        }

        let originals = table.entries().map(read_entry).collect();
        let entry_lists = table
            .entries()
            .map(|entry| entry_pages(entry).to_vec())
            .collect();

        let installed = unsafe { InlineHook::keep_data(target, table.bytes()) }?;

        *SECTION.lock() = Some(SectionState {
            table,
            arms,
            preference,
            originals,
            pages: entry_lists,
            laid_out: Vec::new(),
            plan: None,
            decided: None,
        });

        Ok(installed)
    }
}

pub struct SettingsSidebarEntry;

#[cfg(windows)]
fn copies(instruction: &Instruction, into: Register, from: Register) -> bool {
    instruction.mnemonic() == Mnemonic::Mov
        && instruction.op0_kind() == OpKind::Register
        && instruction.op0_register() == into
        && instruction.op1_kind() == OpKind::Register
        && instruction.op1_register() == from
}

#[cfg(windows)]
fn reads(instruction: &Instruction, into: Register, base: Register, offset: u64) -> bool {
    instruction.mnemonic() == Mnemonic::Mov
        && instruction.op0_kind() == OpKind::Register
        && instruction.op0_register() == into
        && instruction.op1_kind() == OpKind::Memory
        && instruction.memory_base() == base
        && instruction.memory_index() == Register::None
        && instruction.memory_displacement64() == offset
}

#[cfg(windows)]
fn reads_byte(instruction: &Instruction, into: Register, base: Register) -> bool {
    reads(instruction, into, base, 0) && instruction.memory_size() == MemorySize::UInt8
}

#[cfg(windows)]
fn direct_call(instruction: &Instruction) -> bool {
    instruction.mnemonic() == Mnemonic::Call && instruction.op0_kind() == OpKind::NearBranch64
}

#[cfg(windows)]
fn tests_filter_result(instruction: &Instruction) -> bool {
    instruction.mnemonic() == Mnemonic::Test
        && instruction.op0_register() == Register::AL
        && instruction.op1_register() == Register::AL
}

#[cfg(windows)]
fn branches_on_filter_result(instruction: &Instruction) -> bool {
    matches!(instruction.mnemonic(), Mnemonic::Je | Mnemonic::Jne)
        && instruction.op0_kind() == OpKind::NearBranch64
}

#[cfg(windows)]
fn is_win64_visibility_filter(code: &[Instruction], at: usize) -> bool {
    let Some(start) = code
        .iter()
        .position(|instruction| instruction.ip() as usize == at)
    else {
        return false;
    };
    let tail = &code[start..];
    let Some(
        [
            push_rsi,
            push_rdi,
            push_rbx,
            stack,
            filter,
            filter_state,
            page,
            matcher,
            matcher_context,
            first_call,
            retain_page,
            matcher_input,
            page_value,
            matcher_result,
            second_call,
            result,
            branch,
            section,
            section_state,
            section_page,
            ..,
        ],
    ) = tail.get(..20)
    else {
        return false;
    };

    push_rsi.mnemonic() == Mnemonic::Push
        && push_rsi.op0_register() == Register::RSI
        && push_rdi.mnemonic() == Mnemonic::Push
        && push_rdi.op0_register() == Register::RDI
        && push_rbx.mnemonic() == Mnemonic::Push
        && push_rbx.op0_register() == Register::RBX
        && stack.mnemonic() == Mnemonic::Sub
        && stack.op0_register() == Register::RSP
        && stack.immediate64() == 0x20
        && reads(filter, Register::RDI, Register::RCX, 0)
        && reads(filter_state, Register::RAX, Register::RDI, 0)
        && reads_byte(page, Register::BL, Register::RDX)
        && reads(matcher, Register::RSI, Register::RAX, 0)
        && reads(matcher_context, Register::RCX, Register::RAX, 8)
        && direct_call(first_call)
        && copies(retain_page, Register::R9, Register::RDX)
        && copies(matcher_input, Register::RCX, Register::RSI)
        && (copies(page_value, Register::EDX, Register::EBX)
            || (page_value.mnemonic() == Mnemonic::Movzx
                && page_value.op0_register() == Register::EDX
                && page_value.op1_register() == Register::BL))
        && copies(matcher_result, Register::R8, Register::RAX)
        && direct_call(second_call)
        && tests_filter_result(result)
        && branches_on_filter_result(branch)
        && reads(section, Register::RAX, Register::RDI, 8)
        && reads(section_state, Register::RDX, Register::RAX, 0)
        && copies(section_page, Register::ECX, Register::EBX)
}

#[cfg(windows)]
fn sidebar_renderers(image: &MainImage) -> BTreeSet<usize> {
    let locations = image.locations_naming(SIDEBAR_SOURCE);
    image
        .lea_references(&locations)
        .into_iter()
        .filter_map(|site| image.function_at(site).map(|function| function.start))
        .collect()
}

#[cfg(windows)]
fn is_called_from_sidebar(image: &MainImage, target: usize, renderers: &BTreeSet<usize>) -> bool {
    image
        .direct_call_references(target)
        .into_iter()
        .any(|site| {
            let Some(filter_map) = image.function_at(site) else {
                return false;
            };
            let Some(code) = image.function_code(filter_map.start) else {
                return false;
            };
            let Some(index) = code
                .iter()
                .position(|instruction| instruction.ip() as usize == site)
            else {
                return false;
            };
            code.get(index + 1).is_some_and(tests_filter_result)
                && code.get(index + 2).is_some_and(branches_on_filter_result)
                && image
                    .direct_call_references(filter_map.start)
                    .into_iter()
                    .filter_map(|caller| image.function_at(caller).map(|function| function.start))
                    .any(|caller| renderers.contains(&caller))
        })
}

#[cfg(windows)]
fn win64_visibility_filter(image: &MainImage) -> Located {
    let Ok(anchor) = VISIBILITY_FILTER_WIN64_ANCHOR.parse::<Pattern>() else {
        return Located::NotFound;
    };
    let renderers = sidebar_renderers(image);

    if renderers.is_empty() {
        return Located::NotFound;
    }

    let found: BTreeSet<usize> = image
        .find_all(&anchor)
        .into_iter()
        .filter_map(|site| {
            let function = image.function_at(site)?;
            let code = image.function_code(function.start)?;
            (function.start == site
                && is_win64_visibility_filter(&code, site)
                && is_called_from_sidebar(image, function.start, &renderers))
            .then_some(function.start)
        })
        .collect();
    match found.into_iter().collect::<Vec<_>>()[..] {
        [] => Located::NotFound,
        [target] => Located::At(target),
        _ => Located::Ambiguous,
    }
}

impl Hook for SettingsSidebarEntry {
    fn id(&self) -> &'static str {
        "settings-sidebar-entry"
    }

    fn summary(&self) -> &'static str {
        "shows the vibecord page in the settings sidebar"
    }

    fn requires(&self) -> &'static [Need] {
        &[
            Need::Kit(KitId::SettingsPages),
            Need::AnyHook(&[
                HookName::BodyPhoenixDev,
                HookName::BodyPartyMode,
                HookName::OwnPage,
            ]),
        ]
    }

    fn locate(&self, image: &MainImage, _kits: &Kits, _found: &mut Found) -> Located {
        #[cfg(unix)]
        {
            match VISIBILITY_FILTER.parse() {
                Ok(pattern) => image.locate(&pattern),
                Err(_) => Located::NotFound,
            }
        }

        #[cfg(windows)]
        {
            win64_visibility_filter(image)
        }
    }

    unsafe fn install(
        &self,
        target: *mut u8,
        _kits: &Kits,
        _found: &Found,
    ) -> Result<InlineHook, HookError> {
        unsafe {
            InlineHook::install_with(target, visible_detour as *const u8, |trampoline| {
                VISIBLE_ORIGINAL.set(trampoline as usize);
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

    fn requires(&self) -> &'static [Need] {
        &[
            Need::Kit(KitId::View),
            Need::AnyHook(&[
                HookName::BodyPhoenixDev,
                HookName::BodyPartyMode,
                HookName::OwnPage,
            ]),
        ]
    }

    fn locate(&self, _image: &MainImage, kits: &Kits, _found: &mut Found) -> Located {
        kits.view
            .and_then(|view| view.search)
            .map_or(Located::NotFound, |search| Located::At(search.function))
    }

    unsafe fn install(
        &self,
        target: *mut u8,
        _kits: &Kits,
        _found: &Found,
    ) -> Result<InlineHook, HookError> {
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

        prologue.extend(rel32(code + prologue.len() + 4, table));
        prologue.extend([0x48, 0x63, 0x04, 0x81, 0x48, 0x01, 0xc8, 0xff, 0xe0]);
        put(memory, 0, &prologue);
        put(memory, 0x40, &[0xc3]);

        let mut arm = vec![0x48, 0x8d, 0x05, 0, 0, 0, 0, 0x48, 0x8d, 0x35];

        arm.extend(rel32(code + KEY_SITE + 7, data + KEY_AT));
        arm.extend([0x6a, 0x13, 0x5a]);
        #[cfg(unix)]
        arm.extend([0x48, 0xb9]);
        #[cfg(windows)]
        arm.extend([0x49, 0xb9]);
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

        image_over(memory).with_functions(std::iter::once(code..code + TRANSLATE).collect())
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

    const GENERAL_KEY: &[u8] = b"USER_SETTINGS_USER_SECTION";
    const NORMAL_HIDDEN: [u8; 6] = [0, 13, 22, 23, 24, 25];
    const EVERY_PAGE: PageSet = PageSet(u32::MAX);
    const STAFF_HIDDEN: [u8; 3] = [0, 13, 16];
    const PARTY_MODE_SHOWN_HIDDEN: [u8; 2] = [0, 13];

    fn section_image(memory: &mut [u8], other_gap: usize) -> (MainImage, usize) {
        let base = memory.as_ptr() as usize;
        let data = base + CODE_LEN;
        let pages = data + 0x60;
        let general = (data + 0x80).next_multiple_of(8);
        let staff = general + SECTION_ENTRY_LEN;
        let other = staff + other_gap;

        put(memory, CODE_LEN, STAFF_SECTION_KEY);
        put(memory, CODE_LEN + 0x20, OTHER_SECTION_KEY);
        put(memory, CODE_LEN + 0x40, GENERAL_KEY);
        put(memory, CODE_LEN + 0x60, &[1, 2, 22, 23, 24, 17, 25]);

        let entry = |key: usize, key_len: usize, pages: usize, len: usize| {
            [0, key, key_len, 0, 0, 0, pages, len]
                .into_iter()
                .flat_map(|word: usize| word.to_le_bytes())
                .collect::<Vec<u8>>()
        };

        put(
            memory,
            general - base,
            &entry(data + 0x40, GENERAL_KEY.len(), pages, 2),
        );
        put(
            memory,
            staff - base,
            &entry(data, STAFF_SECTION_KEY.len(), pages + 2, 3),
        );
        put(
            memory,
            other - base,
            &entry(data + 0x20, OTHER_SECTION_KEY.len(), pages + 5, 2),
        );

        (image_over(memory), general)
    }

    #[test]
    fn finds_every_section_up_to_staff_and_other() {
        let mut memory = vec![0x90_u8; CODE_LEN * 2];

        let (image, general) = section_image(&mut memory, SECTION_ENTRY_LEN);
        let staff = general + SECTION_ENTRY_LEN;

        let table = section_table(&image).unwrap();

        assert_eq!(
            table,
            SectionTable {
                first: general,
                staff,
                other: staff + SECTION_ENTRY_LEN,
            }
        );
        assert_eq!((table.staff_index(), table.other_index()), (1, 2));
        assert_eq!(table.entries().count(), 3);
        assert_eq!(section_pages_in(&image, staff), Some(&[22, 23, 24][..]));
    }

    #[test]
    fn sections_that_are_not_neighbours_are_refused() {
        let mut memory = vec![0x90_u8; CODE_LEN * 2];

        let (image, _) = section_image(&mut memory, 2 * SECTION_ENTRY_LEN);

        assert_eq!(section_table(&image), None);
    }

    fn sidebar() -> Vec<Vec<u8>> {
        vec![
            vec![1, 2, 3, 8],
            vec![10, 11, 12, 13, 14, 15, 16],
            vec![22, 23, 24],
            vec![17, 25],
        ]
    }

    fn preference() -> Vec<u8> {
        preference_order(25, &[22, 23], &[Some(16), Some(0), Some(13)], EVERY_PAGE)
    }

    #[test]
    fn prefers_phoenix_dev_and_the_staff_pages_then_the_spares() {
        assert_eq!(preference(), [25, 22, 23, 16, 0, 13]);
        assert_eq!(
            preference_order(25, &[22, 23], &[Some(25), None, Some(0)], EVERY_PAGE),
            [25, 22, 23, 0]
        );
    }

    #[test]
    fn a_page_sharing_its_arm_with_others_is_never_borrowed() {
        let (shared, profiles, party_mode, dev) = (0x10, 0x20, 0x30, 0x40);
        let mut arms = [shared; 31];

        arms[0] = profiles;
        arms[13] = party_mode;
        arms[25] = dev;

        let own_arms = pages_with_an_arm_of_their_own(&arms);

        assert_eq!(own_arms, [0, 13, 25].into_iter().collect());
        assert!(!own_arms.contains(16));
        assert!(!own_arms.contains(200));
        assert_eq!(
            preference_order(25, &[22, 23], &[Some(16), Some(0), Some(13)], own_arms),
            [25, 0, 13]
        );
    }

    #[test]
    fn a_normal_account_takes_phoenix_dev_and_the_hidden_staff_pages() {
        let plan = plan_section(&preference(), &[22, 23, 24], |page| {
            !NORMAL_HIDDEN.contains(&page)
        })
        .unwrap();

        let slices = section_slices(&sidebar(), 2, 3, &plan.slots);

        assert_eq!(plan.slots, [25, 22, 23]);
        assert!(!plan.staff_below);
        assert_eq!(slices[1], [10, 11, 12, 13, 14, 15, 16]);
        assert_eq!(slices[2], [25, 22, 23]);
        assert_eq!(slices[3], [24, 17]);
    }

    #[test]
    fn a_staff_account_pushes_staff_only_below_the_section() {
        let plan = plan_section(&preference(), &[22, 23, 24], |page| {
            !STAFF_HIDDEN.contains(&page)
        })
        .unwrap();

        let slices = section_slices(&sidebar(), 2, 3, &plan.slots);

        assert_eq!(plan.slots, [16, 0, 13]);
        assert!(plan.staff_below);
        assert_eq!(slices[0], [1, 2, 3, 8]);
        assert_eq!(slices[1], [10, 11, 12, 14, 15]);
        assert_eq!(slices[2], [16, 0, 13]);
        assert_eq!(slices[3], [22, 23, 24, 17, 25]);
    }

    #[test]
    fn two_hidden_pages_make_a_section_of_two_rows() {
        let plan = plan_section(&preference(), &[22, 23, 24], |page| {
            !PARTY_MODE_SHOWN_HIDDEN.contains(&page)
        })
        .unwrap();

        let slices = section_slices(&sidebar(), 2, 3, &plan.slots);

        assert_eq!(plan.slots, [0, 13]);
        assert!(plan.staff_below);
        assert_eq!(slices[1], [10, 11, 12, 14, 15, 16]);
        assert_eq!(slices[2], [0, 13]);
        assert_eq!(slices[3], [22, 23, 24, 17, 25]);
    }

    #[test]
    fn one_hidden_page_makes_a_section_of_one_row() {
        let plan = plan_section(&preference(), &[22, 23, 24], |page| page != 0).unwrap();

        assert_eq!(plan.slots, [0]);
        assert!(plan.staff_below);
    }

    #[test]
    fn no_hidden_page_leaves_the_sidebar_alone() {
        let plan = plan_section(&preference(), &[22, 23, 24], |_| true);

        assert_eq!(plan, None);
    }

    #[test]
    fn borrows_the_first_candidate_phoenix_hides() {
        let candidates = [Some(25), Some(13)];

        assert_eq!(choose_borrowed(&candidates, |_| false), Some(25));
        assert_eq!(choose_borrowed(&candidates, |page| page == 25), Some(13));
        assert_eq!(choose_borrowed(&candidates, |_| true), None);
        assert_eq!(choose_borrowed(&[None, Some(13)], |_| false), Some(13));
    }

    fn pages_with_arms(own_arms: PageSet, dispatch_pages: PageSet) -> SettingsPages {
        SettingsPages {
            title: 0x1000,
            translate: 0x1100,
            candidate_pages: [Some(25), Some(13)],
            candidates: [None, None],
            spares: [Some(16), Some(0), Some(13)],
            dispatch: Some(0x2000),
            own_arms,
            dispatch_pages,
            own_page: None,
            sections: None,
            view: None,
        }
    }

    #[test]
    fn hosted_pages_are_eligible_only_when_hosted_routing_installed() {
        let own_arms: PageSet = [0, 13, 22, 23, 25].into_iter().collect();
        let dispatch_pages: PageSet = (0_u8..31).collect();

        let pages = pages_with_arms(own_arms, dispatch_pages);

        assert!(pages.has_hosted_pages());
        assert_eq!(pages.eligible_pages(false), own_arms);
        assert_eq!(pages.eligible_pages(true), dispatch_pages);
        assert_eq!(
            preference_order(
                25,
                &[22, 23],
                &[Some(16), Some(0), Some(13)],
                pages.eligible_pages(false),
            ),
            [25, 22, 23, 0, 13]
        );
        assert_eq!(
            preference_order(
                25,
                &[22, 23],
                &[Some(16), Some(0), Some(13), Some(31)],
                pages.eligible_pages(true),
            ),
            [25, 22, 23, 16, 0, 13]
        );

        let normal_without = plan_section(
            &preference_order(
                25,
                &[22, 23],
                &[Some(16), Some(0), Some(13)],
                pages.eligible_pages(false),
            ),
            &[22, 23, 24],
            |page| !NORMAL_HIDDEN.contains(&page),
        )
        .unwrap();
        let normal_with = plan_section(
            &preference_order(
                25,
                &[22, 23],
                &[Some(16), Some(0), Some(13)],
                pages.eligible_pages(true),
            ),
            &[22, 23, 24],
            |page| !NORMAL_HIDDEN.contains(&page),
        )
        .unwrap();

        assert_eq!(normal_without.slots, [25, 22, 23]);
        assert_eq!(normal_with.slots, [25, 22, 23]);
    }

    #[test]
    fn a_build_where_no_hidden_page_has_an_arm_of_its_own_still_fills_the_section() {
        let own_arms: PageSet = [6, 7, 12, 21, 25, 30].into_iter().collect();
        let dispatch_pages: PageSet = (0_u8..31).collect();

        let pages = pages_with_arms(own_arms, dispatch_pages);
        let spares = [Some(16), Some(0), Some(13)];

        let without = preference_order(25, &[22, 23], &spares, pages.eligible_pages(false));
        let with = preference_order(25, &[22, 23], &spares, pages.eligible_pages(true));

        assert_eq!(without, [25]);
        assert_eq!(with, [25, 22, 23, 16, 0, 13]);

        assert_eq!(
            plan_section(&without, &[22, 23, 24], |page| !STAFF_HIDDEN
                .contains(&page)),
            None
        );

        let staff =
            plan_section(&with, &[22, 23, 24], |page| !STAFF_HIDDEN.contains(&page)).unwrap();
        let two_hidden = plan_section(&with, &[22, 23, 24], |page| {
            !PARTY_MODE_SHOWN_HIDDEN.contains(&page)
        })
        .unwrap();
        let normal_without = plan_section(&without, &[22, 23, 24], |page| {
            !NORMAL_HIDDEN.contains(&page)
        })
        .unwrap();
        let normal_with =
            plan_section(&with, &[22, 23, 24], |page| !NORMAL_HIDDEN.contains(&page)).unwrap();

        assert_eq!(staff.slots, [16, 0, 13]);
        assert!(staff.staff_below);
        assert_eq!(two_hidden.slots, [0, 13]);
        assert!(two_hidden.staff_below);
        assert_eq!(normal_without.slots, [25]);
        assert_eq!(normal_with.slots, [25, 22, 23]);
    }

    #[test]
    fn route_hosted_page_sends_borrowed_pages_to_page_area_and_keeps_phoenix_pages() {
        let role = |page| (page == 16).then_some(Role::Plugins);

        assert!(!route_hosted_page(16, role, || panic!(
            "borrowed pages never ask Phoenix"
        )));
        assert!(route_hosted_page(11, role, || true));
        assert!(!route_hosted_page(25, role, || false));
    }

    #[test]
    fn finds_by_pointer_and_by_value_hosted_checks_and_refuses_incomplete_code() {
        let mut memory = vec![0x90_u8; CODE_LEN * 2];

        let code = memory.as_ptr() as usize;
        let data = code + CODE_LEN;
        let callee = code + 0x180;

        put(&mut memory, 0x180, &[0xc3]);
        put(
            &mut memory,
            CODE_LEN + SLOT_AT,
            &(callee as u64).to_le_bytes(),
        );

        let mut by_ptr = vec![
            0x48, 0x8d, 0x74, 0x24, 0x10, 0x88, 0x06, 0x49, 0x8d, 0x7e, 0x38,
        ];

        let ptr_call_at = by_ptr.len();

        by_ptr.extend([0xff, 0x15]);
        by_ptr.extend(rel32(code + by_ptr.len() + 4, data + SLOT_AT));
        by_ptr.extend([
            0x84, 0xc0, 0x74, 0x07, 0xff, 0x51, 0x38, 0x84, 0xc0, 0x74, 0x05, 0x90, 0x90, 0x90,
            0x90, 0x90, 0xc3,
        ]);
        put(&mut memory, 0, &by_ptr);

        let mut by_val = vec![0x0f, 0xb6, 0x74, 0x24, 0x28, 0x4c, 0x89, 0xf7];
        let val_base = 0x80;

        let val_call_at = val_base + by_val.len();

        by_val.extend([0xff, 0x15]);
        by_val.extend(rel32(code + val_base + by_val.len() + 4, data + SLOT_AT));
        by_val.extend([
            0x84, 0xc0, 0x74, 0x07, 0xff, 0x51, 0x30, 0x84, 0xc0, 0x74, 0x05, 0x90, 0x90, 0x90,
            0x90, 0x90, 0xc3,
        ]);
        put(&mut memory, val_base, &by_val);

        let mut missing_override = vec![
            0x48, 0x8d, 0x74, 0x24, 0x10, 0x88, 0x06, 0x49, 0x8d, 0x7e, 0x38, 0xff, 0x15,
        ];
        let missing_base = 0x100;

        missing_override.extend(rel32(
            code + missing_base + missing_override.len() + 4,
            data + SLOT_AT,
        ));
        missing_override.extend([0x84, 0xc0, 0x74, 0x02, 0x90, 0x90, 0xc3]);
        put(&mut memory, missing_base, &missing_override);

        let image = image_over(&memory);

        let found_ptr = hosted_check_in(&image, &asm::decode(&by_ptr, code));
        let found_val = hosted_check_in(&image, &asm::decode(&by_val, code + val_base));
        let found_missing =
            hosted_check_in(&image, &asm::decode(&missing_override, code + missing_base));

        assert_eq!(
            found_ptr,
            Some(HostedCheck {
                site: code + ptr_call_at,
                callee,
                arg: HostedPageArg::ByPointer,
            })
        );
        assert_eq!(
            found_val,
            Some(HostedCheck {
                site: code + val_call_at,
                callee,
                arg: HostedPageArg::ByValue,
            })
        );
        assert_eq!(found_missing, None);
    }

    #[test]
    fn hosted_pages_hook_is_left_out_where_no_hosted_path_exists() {
        let memory = vec![0x90_u8; CODE_LEN * 2];
        let image = image_over(&memory);
        let all_own: PageSet = (0_u8..31).collect();
        let mut kits = Kits::default();
        let mut found = Found::default();

        kits.settings_pages = Some(pages_with_arms(all_own, all_own));

        assert!(!kits.settings_pages.unwrap().has_hosted_pages());
        assert_eq!(
            SettingsHostedPages.locate(&image, &kits, &mut found),
            Located::NotInThisBuild
        );
    }
}
