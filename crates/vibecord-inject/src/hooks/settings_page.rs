use std::{
    collections::BTreeSet,
    ffi::c_void,
    panic::catch_unwind,
    sync::{
        OnceLock,
        atomic::{AtomicBool, AtomicU8, AtomicU16, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use iced_x86::{Decoder, DecoderOptions, Instruction, MemorySize, Mnemonic, OpKind, Register};
use parking_lot::Mutex;

use super::{
    asm::{self, decode_following, read_word},
    kits::{KitId, Kits},
    page_model::Role,
    settings_icon,
    settings_view::{self, ViewKit},
};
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
const PROVIDER_DECODE_LIMIT: usize = 3;
const MAX_PAGES: usize = 256;

const DISPATCH_SOURCE: &[u8] = b"src/nav/settings/user/host/section.rs";

const VISIBILITY_FILTER: &str =
    "41 56 53 50 4c 8b 37 49 8b 3e 0f b6 1e 89 de e8 ? ? ? ? 84 c0 74 ? 49 8b 46 08";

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
    pub sections: Option<SectionTable>,
    pub view: Option<ViewKit>,
}

impl SettingsPages {
    fn is_spare_candidate_sharing_its_arm(&self, index: usize) -> bool {
        index != PLUGINS_BODY
            && self.dispatch.is_some()
            && self.candidate_pages[index].is_some_and(|page| !self.own_arms.contains(page))
    }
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
    arms: ArmPatch,
    preference: Vec<u8>,
    originals: Vec<EntryWords>,
    pages: Vec<Vec<u8>>,
    laid_out: Vec<(Vec<u8>, Slices)>,
    plan: Option<SectionPlan>,
    decided: Option<Instant>,
}

static RESOLVED: OnceLock<SettingsPages> = OnceLock::new();
static TITLE_ORIGINAL: AtomicUsize = AtomicUsize::new(0);
static VISIBLE_ORIGINAL: AtomicUsize = AtomicUsize::new(0);
static BORROWED: AtomicU16 = AtomicU16::new(NO_PAGE);
static BODY_READY: [AtomicBool; CANDIDATES] = [const { AtomicBool::new(false) }; CANDIDATES];
static BODY_ORIGINAL: [AtomicUsize; CANDIDATES] = [const { AtomicUsize::new(0) }; CANDIDATES];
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

    let own_arms = table
        .map(|table| pages_with_an_arm_of_their_own(&dispatch_arms(image, table)))
        .unwrap_or_default();

    let candidate_pages =
        CANDIDATE_KEYS.map(|key| candidate_page(image, title, key).part("candidates"));
    let candidates = candidate_pages.map(|page| {
        let page = page.filter(|page| own_arms.contains(*page))?;
        let provider = provider_call(image, table?, page).part("provider")?;

        Some(Candidate { page, provider })
    });
    let view = settings_view::resolve(image, translate).part("view");
    let spares = SPARE_KEYS.map(|key| candidate_page(image, title, key));
    let sections = section_table(image).part("sections");

    Some(SettingsPages {
        title,
        translate,
        candidate_pages,
        candidates,
        spares,
        dispatch: table,
        own_arms,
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
            read_word(image, entry + ENTRY_KEY_LEN_AT) == Some(key.len())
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

fn section_table(image: &MainImage) -> Option<SectionTable> {
    let staff = section_entry(image, STAFF_SECTION_KEY).part("staff")?;
    let other = section_entry(image, OTHER_SECTION_KEY).part("other")?;

    if other != staff + SECTION_ENTRY_LEN {
        return None;
    }

    let mut first = staff;

    while staff - first < MOST_SECTIONS * SECTION_ENTRY_LEN
        && let Some(previous) = first.checked_sub(SECTION_ENTRY_LEN)
        && is_section_entry(image, previous)
    {
        first = previous;
    }

    Some(SectionTable {
        first,
        staff,
        other,
    })
}

fn entry_pages(entry: usize) -> &'static [u8] {
    let words = read_entry(entry);

    unsafe { std::slice::from_raw_parts(words[6] as *const u8, words[7]) }
}

fn slot_preference(pages: &SettingsPages) -> Option<Vec<u8>> {
    let table = pages.sections?;
    let plugins = pages.candidates[PLUGINS_BODY]?;

    let staff = entry_pages(table.staff);

    Some(preference_order(
        plugins.page,
        staff.get(..STAFF_SLOTS)?,
        &pages.spares,
        pages.own_arms,
    ))
    .filter(|preference| !preference.is_empty())
}

pub fn preference_order(
    plugins_page: u8,
    staff: &[u8],
    spares: &[Option<u8>],
    own_arms: PageSet,
) -> Vec<u8> {
    let mut order = Vec::new();

    for page in std::iter::once(plugins_page)
        .chain(staff.iter().copied())
        .chain(spares.iter().flatten().copied())
    {
        if own_arms.contains(page) && !order.contains(&page) {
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

fn route_arms(arms: &ArmPatch, slots: &[u8]) {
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
            route_arms(&self.arms, &[]);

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

        route_arms(&self.arms, &plan.slots);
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
    let locations = image.locations_naming(DISPATCH_SOURCE);

    let functions: BTreeSet<usize> = image
        .lea_references(&locations)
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

pub fn pages_with_an_arm_of_their_own(arms: &[usize]) -> PageSet {
    (0_u8..)
        .zip(arms)
        .filter(|(_, arm)| arms.iter().filter(|other| other == arm).count() == 1)
        .map(|(page, _)| page)
        .collect()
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

    decode(image, arm, PROVIDER_DECODE_LIMIT)
        .iter()
        .find(|instruction| {
            instruction.mnemonic() == Mnemonic::Call && instruction.is_ip_rel_memory_operand()
        })
        .and_then(|call| {
            let getter = read_word(image, call.ip_rel_memory_address() as usize)?;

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

    decode_following(image, tail, TAIL_DECODE_LIMIT)
        .iter()
        .find(|instruction| {
            instruction.mnemonic() == Mnemonic::Call && instruction.is_ip_rel_memory_operand()
        })
        .and_then(|call| read_word(image, call.ip_rel_memory_address() as usize))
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

    let borrowed_before = BORROWED.swap(borrowed.map_or(NO_PAGE, u16::from), Ordering::AcqRel);

    if borrowed_before != BORROWED.load(Ordering::Acquire) {
        settings_icon::show_icons();
    }

    if borrowed == Some(page) {
        return catch_unwind(settings_view::search_lists_vibecord).unwrap_or(true);
    }

    original_visible(filter, page)
}

extern "C" fn body_detour<const INDEX: usize>(cx: *mut c_void) -> Provider {
    let section_body = INDEX == PLUGINS_BODY && SECTION_ON.load(Ordering::Acquire);

    let opened = if section_body {
        OPENED_PAGE.swap(u8::MAX, Ordering::AcqRel)
    } else {
        u8::MAX
    };
    let role = resolved()
        .and_then(|pages| pages.candidates[INDEX])
        .and_then(|candidate| role_of(if section_body { opened } else { candidate.page }));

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
                TITLE_ORIGINAL.store(trampoline as usize, Ordering::Release);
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

        if pages.is_spare_candidate_sharing_its_arm(INDEX) {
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
        let Some(candidate) = resolved().and_then(|pages| pages.candidates[INDEX]) else {
            return Err(HookError::Unresolved { ip: target as u64 });
        };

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
            Need::Hook(HookName::BodyPhoenixDev),
        ]
    }

    fn locate(&self, _image: &MainImage, kits: &Kits, _found: &mut Found) -> Located {
        let found = kits
            .settings_pages
            .filter(|pages| slot_preference(pages).is_some())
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

        let Some((preference, plugins)) = resolved()
            .and_then(|pages| Some((slot_preference(&pages)?, pages.candidates[PLUGINS_BODY]?)))
        else {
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
            Need::Hook(HookName::SectionArms),
        ]
    }

    fn locate(&self, _image: &MainImage, kits: &Kits, _found: &mut Found) -> Located {
        let found = kits.settings_pages.and_then(|pages| pages.sections);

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
        let (Some(table), Some(preference), Some(arms)) =
            (pages.sections, slot_preference(&pages), ARMS.lock().take())
        else {
            return Err(unresolved);
        };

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
            Need::AnyHook(&[HookName::BodyPhoenixDev, HookName::BodyPartyMode]),
        ]
    }

    fn locate(&self, image: &MainImage, _kits: &Kits, _found: &mut Found) -> Located {
        match VISIBILITY_FILTER.parse() {
            Ok(pattern) => image.locate(&pattern),
            Err(_) => Located::NotFound,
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

    fn requires(&self) -> &'static [Need] {
        &[
            Need::Kit(KitId::View),
            Need::AnyHook(&[HookName::BodyPhoenixDev, HookName::BodyPartyMode]),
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
}
