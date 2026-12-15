use std::{
    collections::HashMap,
    ffi::c_void,
    panic::{AssertUnwindSafe, catch_unwind},
    process::{Command, Stdio},
    sync::{
        OnceLock,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use iced_x86::{Decoder, DecoderOptions, Instruction, Mnemonic, OpKind, Register};
use parking_lot::Mutex;
use serde_json::Value;
use tracing::warn;
use vibecord_control::{
    AboutView, Client, MultiChoiceOption, PluginView, Request, Response, Saved, SettingKindView,
    SettingView, setting_label,
};

use super::{
    flex_style::{self, CellSetters},
    page_model::{
        self, BACK_ARGUMENT, CONFIG_ARGUMENT, DATA_ARGUMENT, NumberRow, PageLink, Role,
        SETTINGS_ARGUMENT, TextRow,
    },
    plugin_switches, silent_typing_button,
    text_field::{self, FieldKind, Handle, Placeholder, TextFieldKit},
};
use crate::{
    hook::{HookError, InlineHook},
    image::MainImage,
};

const SWITCH_ANCHOR: &[u8] = b"set-devmode";
const ROW_ANCHOR: &[u8] = b"developer_mode";
const HEADING_ANCHOR: &[u8] = b"DESKTOP_PHOENIX_FOLDERS";
const HEADING_DECODE_BYTES: usize = 0x80;
const SEARCH_ANCHOR: &[u8] = b"user-settings-search";
const SEARCH_CALLER_BYTES: usize = 0x200;
const SEARCH_CALLEE_BYTES: usize = 0x400;
const SEARCH_OFFSET_WITHIN: usize = 16;
const QUERY_MAX_LEN: usize = 256;
const SECTION_SPACER: &str = " ";
const PLUGINS_HEADING: &str = "Plugins";
const GRID_COLUMNS: usize = 2;
const GRID_CELL_PADDING: [[f32; 4]; GRID_COLUMNS] =
    [[0.75, 0.75, 0.75, 0.0], [0.75, 0.0, 0.75, 0.75]];
const TEXT_FIELD_PADDING: [f32; 4] = [0.75, 0.0, 0.75, 0.0];
const SEARCH_FIELD_PADDING: [f32; 4] = [0.75, 0.0, 0.25, 0.0];
const LISTING_THREAD: &str = "vibecord-listing";
const INJECT_CACHE_KEY: &str = "vibecord/inject";
const OPENER: &str = "xdg-open";
const ARM_DECODE_BYTES: usize = 0x400;
const KEYED_DECODE_BYTES: usize = 0x110;
const FALLBACK_CONVERSIONS: usize = 2;
const SHORT_ARM_DECODE_BYTES: usize = 0x80;
const CLICK_DECODE_LIMIT: usize = 48;
const MAX_VTABLE_ALIGN: usize = 16;
const COLUMN_STYLES: usize = 2;

const AFTER_SWITCH_ID: usize = 11;
const SWITCH_AT: usize = 0;
const TRANSLATE_AT: usize = 1;
const LABEL_AT: usize = 2;
const RICH_TRANSLATE_AT: usize = 4;
const DESCRIPTION_AT: usize = 5;
const ON_CLICK_AT: usize = 7;
const ROW_ELEMENT_AT: usize = 8;
const KEYED_AT: usize = 9;
const CHILD_AT: usize = 10;

const CONTROL_TIMEOUT: Duration = Duration::from_millis(250);
const PLUGINS_FRESH_FOR: Duration = Duration::from_secs(2);
const SHARED_FOREVER: usize = 1 << 40;
const SCRATCH_BYTES: usize = 0x1000;
const BACK_ROW_ID: &str = "vibecord-back-row";
const BACK_GAP_REMS: f32 = 0.5;
const SEARCH_FIELD_OWNER: &str = "";
const SEARCH_FIELD_KEY: &str = "plugin-search";
const SEARCH_FIELD_ID: &str = "vibecord-plugin-search";
const SEARCH_PLACEHOLDER: Placeholder = Placeholder {
    key: "VIBECORD_PLUGIN_SEARCH_PLACEHOLDER",
    text: "Search plugins",
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    Call { target: Option<usize> },
    Lea { address: usize },
    LoadRdi,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ArmPicks {
    pub div: usize,
    pub location: usize,
    pub column: [usize; COLUMN_STYLES],
    pub switch: usize,
    pub label: usize,
    pub rich_translate: usize,
    pub description: usize,
    pub on_click: usize,
    pub row_element: usize,
    pub keyed: usize,
    pub child: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Heading {
    pub make: usize,
    pub append: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SearchQuery {
    pub offset: usize,
    pub as_str: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SearchFilter {
    pub function: usize,
    pub query: SearchQuery,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ViewKit {
    pub picks: ArmPicks,
    pub translate: usize,
    pub into_any: usize,
    pub click_slot: usize,
    pub heading: Option<Heading>,
    pub search: Option<SearchFilter>,
    pub flex: Option<CellSetters>,
    pub into_element: Option<usize>,
    pub text_field: Option<TextFieldKit>,
}

fn calls(steps: &[Step]) -> impl Iterator<Item = Option<usize>> + '_ {
    steps.iter().filter_map(|step| match step {
        Step::Call { target } => Some(*target),
        _ => None,
    })
}

pub fn pick_arm(
    steps: &[Step],
    switch_id: usize,
    translate: usize,
    is_row_id: impl Fn(usize) -> bool,
) -> Option<ArmPicks> {
    let anchor = steps
        .iter()
        .position(|step| *step == Step::Lea { address: switch_id })?;
    let (before, after) = steps.split_at(anchor);

    let div_at = before
        .iter()
        .position(|step| matches!(step, Step::Call { .. }))?;
    let location = before[..div_at].iter().rev().find_map(|step| match step {
        Step::Lea { address } => Some(*address),
        _ => None,
    })?;

    let mut leading = calls(before);

    let div = leading.next()??;
    let column = [leading.next()??, leading.next()??];

    let following: Vec<Option<usize>> = calls(after).take(AFTER_SWITCH_ID).collect();
    let picked = |index: usize| following.get(index).copied().flatten();

    if picked(TRANSLATE_AT)? != translate {
        return None;
    }

    let keyed_call = after
        .iter()
        .enumerate()
        .filter(|(_, step)| matches!(step, Step::Call { .. }))
        .nth(KEYED_AT)?
        .0;
    let row_id = after[..keyed_call]
        .iter()
        .rev()
        .find_map(|step| match step {
            Step::Lea { address } => Some(*address),
            _ => None,
        })?;

    if !is_row_id(row_id) {
        return None;
    }

    Some(ArmPicks {
        div,
        location,
        column,
        switch: picked(SWITCH_AT)?,
        label: picked(LABEL_AT)?,
        rich_translate: picked(RICH_TRANSLATE_AT)?,
        description: picked(DESCRIPTION_AT)?,
        on_click: picked(ON_CLICK_AT)?,
        row_element: picked(ROW_ELEMENT_AT)?,
        keyed: picked(KEYED_AT)?,
        child: picked(CHILD_AT)?,
    })
}

pub fn pick_into_any(arms: &[Vec<Step>], div: usize) -> Option<usize> {
    let mut found = None;

    for steps in arms {
        let mut after_div = false;
        let mut loaded = false;

        for step in steps {
            match step {
                Step::Call { target } if after_div => {
                    if loaded && let Some(target) = *target {
                        if found.is_some_and(|known| known != target) {
                            return None;
                        }

                        found = Some(target);
                    }

                    after_div = *target == Some(div);
                    loaded = false;
                }
                Step::Call { target } => {
                    after_div = *target == Some(div);
                    loaded = false;
                }
                Step::LoadRdi => loaded = after_div,
                Step::Lea { .. } => {}
            }
        }
    }

    found
}

pub fn pick_heading(steps: &[Step], translate: usize) -> Option<Heading> {
    let mut after = calls(steps)
        .skip_while(|target| *target != Some(translate))
        .skip(1);

    Some(Heading {
        make: after.next()??,
        append: after.next()??,
    })
}

fn stack_lea_rdi(instruction: &Instruction) -> Option<u64> {
    (instruction.mnemonic() == Mnemonic::Lea
        && instruction.op0_register() == Register::RDI
        && instruction.memory_base() == Register::RSP
        && instruction.memory_index() == Register::None)
        .then(|| instruction.memory_displacement64())
}

fn is_immediate(kind: OpKind) -> bool {
    matches!(
        kind,
        OpKind::Immediate8to64 | OpKind::Immediate32to64 | OpKind::Immediate32
    )
}

pub fn search_query_in(
    instructions: &[Instruction],
    slot_target: impl Fn(&Instruction) -> Option<usize>,
) -> Option<SearchQuery> {
    let add = instructions
        .iter()
        .take(SEARCH_OFFSET_WITHIN)
        .position(|instruction| {
            instruction.mnemonic() == Mnemonic::Add
                && instruction.op0_kind() == OpKind::Register
                && instruction.op0_register() == Register::RSI
                && is_immediate(instruction.op1_kind())
        })?;
    let offset = usize::try_from(instructions[add].immediate(1)).ok()?;
    let copy = stack_lea_rdi(instructions.get(add + 1)?)?;

    let as_str = instructions[add + 2..].windows(2).find_map(|pair| {
        let reads_copy = stack_lea_rdi(&pair[0]) == Some(copy)
            && pair[1].mnemonic() == Mnemonic::Call
            && pair[1].is_ip_rel_memory_operand();

        reads_copy.then(|| slot_target(&pair[1])).flatten()
    })?;

    Some(SearchQuery { offset, as_str })
}

fn resolve_heading(image: &MainImage, translate: usize) -> Option<Heading> {
    let keys = image.find_data(HEADING_ANCHOR);
    let [site] = image.lea_references(&keys)[..] else {
        return None;
    };

    pick_heading(&steps(image, site, HEADING_DECODE_BYTES), translate)
}

fn resolve_search(image: &MainImage) -> Option<SearchFilter> {
    let anchors = image.find_data(SEARCH_ANCHOR);

    let mut found: Vec<SearchFilter> = image
        .lea_references(&anchors)
        .into_iter()
        .filter_map(|site| search_query_after(image, site))
        .collect();

    found.dedup();

    match found[..] {
        [query] => Some(query),
        _ => None,
    }
}

fn search_query_after(image: &MainImage, site: usize) -> Option<SearchFilter> {
    decode(image, site, SEARCH_CALLER_BYTES)
        .iter()
        .take_while(|instruction| instruction.mnemonic() != Mnemonic::Ret)
        .filter(|instruction| {
            instruction.mnemonic() == Mnemonic::Call
                && instruction.op0_kind() == OpKind::NearBranch64
        })
        .find_map(|call| {
            let function = call.near_branch64() as usize;
            let callee = decode(image, function, SEARCH_CALLEE_BYTES);

            let query = search_query_in(&callee, |slot_call| {
                read_usize(image, slot_call.ip_rel_memory_address() as usize)
                    .filter(|target| image.is_code(*target))
            })?;

            Some(SearchFilter { function, query })
        })
}

fn read_usize(image: &MainImage, address: usize) -> Option<usize> {
    let bytes = image.readable(address, 8)?;

    Some(u64::from_le_bytes(bytes.try_into().ok()?) as usize)
}

fn decode(image: &MainImage, at: usize, bytes: usize) -> Vec<Instruction> {
    let Some(code) = image.code(at, bytes).or_else(|| image.code(at, 15)) else {
        return Vec::new();
    };

    Decoder::with_ip(64, code, at as u64, DecoderOptions::NONE)
        .into_iter()
        .take_while(|instruction| !instruction.is_invalid())
        .collect()
}

fn step_of(image: &MainImage, instruction: &Instruction) -> Option<Step> {
    match instruction.mnemonic() {
        Mnemonic::Call => {
            let target = if instruction.is_ip_rel_memory_operand() {
                read_usize(image, instruction.ip_rel_memory_address() as usize)
            } else if instruction.op0_kind() == OpKind::NearBranch64 {
                Some(instruction.near_branch64() as usize)
            } else {
                None
            };

            Some(Step::Call {
                target: target.filter(|target| image.is_code(*target)),
            })
        }
        Mnemonic::Lea if instruction.is_ip_rel_memory_operand() => Some(Step::Lea {
            address: instruction.ip_rel_memory_address() as usize,
        }),
        Mnemonic::Mov
            if instruction.op0_register() == Register::RDI
                && instruction.op1_kind() == OpKind::Memory
                && !instruction.is_ip_rel_memory_operand() =>
        {
            Some(Step::LoadRdi)
        }
        _ => None,
    }
}

fn steps(image: &MainImage, at: usize, bytes: usize) -> Vec<Step> {
    decode(image, at, bytes)
        .iter()
        .filter_map(|instruction| step_of(image, instruction))
        .collect()
}

pub fn click_slot_in(
    instructions: &[Instruction],
    is_vtable: impl Fn(usize) -> bool,
) -> Option<usize> {
    instructions.iter().enumerate().find_map(|(index, lea)| {
        if lea.mnemonic() != Mnemonic::Lea || !lea.is_ip_rel_memory_operand() {
            return None;
        }

        let vtable = lea.ip_rel_memory_address() as usize;
        let register = lea.op0_register();

        if !is_vtable(vtable) {
            return None;
        }

        instructions[index + 1..].iter().find_map(|store| {
            let stores_vtable = store.mnemonic() == Mnemonic::Mov
                && store.op0_kind() == OpKind::Memory
                && store.op1_kind() == OpKind::Register
                && store.op1_register() == register
                && store.memory_base() != Register::RSP
                && store.memory_base() != Register::RIP;

            stores_vtable
                .then(|| (store.memory_displacement64() as usize).checked_sub(8))
                .flatten()
        })
    })
}

fn looks_like_vtable(image: &MainImage, address: usize) -> bool {
    let Some(size) = read_usize(image, address + 8) else {
        return false;
    };
    let Some(align) = read_usize(image, address + 16) else {
        return false;
    };

    align.is_power_of_two() && align <= MAX_VTABLE_ALIGN && size % align == 0
}

pub fn resolve(image: &MainImage, arms: &[usize], translate: usize) -> Option<ViewKit> {
    let switch_ids = image.find_data(SWITCH_ANCHOR);
    let [site] = image.lea_references(&switch_ids)[..] else {
        return None;
    };
    let switch_id = lea_target(image, site)?;

    let arm = arms.iter().copied().filter(|arm| *arm <= site).max()?;
    let arm_steps = steps(image, arm, site - arm + ARM_DECODE_BYTES);

    let picks = pick_arm(&arm_steps, switch_id, translate, |address| {
        image.readable(address, ROW_ANCHOR.len()) == Some(ROW_ANCHOR)
    })?;

    let every_arm: Vec<Vec<Step>> = arms
        .iter()
        .map(|arm| steps(image, *arm, SHORT_ARM_DECODE_BYTES))
        .collect();
    let into_any = pick_into_any(&every_arm, picks.div)?;

    let on_click = decode(image, picks.on_click, CLICK_DECODE_LIMIT * 15);
    let click_slot = click_slot_in(&on_click, |vtable| looks_like_vtable(image, vtable))?;

    Some(ViewKit {
        picks,
        translate,
        into_any,
        click_slot,
        heading: resolve_heading(image, translate),
        search: resolve_search(image),
        flex: flex_style::resolve(image, picks.column[1]),
        into_element: resolve_into_element(image, picks.keyed),
        text_field: text_field::resolve(image),
    })
}

pub fn pick_into_element(keyed: &[Step], inner: impl Fn(usize) -> Vec<Step>) -> Option<usize> {
    let wrapped = calls(keyed).flatten().last()?;

    let mut counted: Vec<(usize, usize)> = Vec::new();

    for target in calls(&inner(wrapped)).flatten() {
        match counted.iter_mut().find(|(known, _)| *known == target) {
            Some((_, count)) => *count += 1,
            None => counted.push((target, 1)),
        }
    }

    match counted
        .iter()
        .filter(|(_, count)| *count == FALLBACK_CONVERSIONS)
        .collect::<Vec<_>>()[..]
    {
        [(target, _)] => Some(*target),
        _ => None,
    }
}

fn steps_until_return(image: &MainImage, at: usize) -> Vec<Step> {
    decode(image, at, KEYED_DECODE_BYTES)
        .iter()
        .take_while(|instruction| instruction.mnemonic() != Mnemonic::Ret)
        .filter_map(|instruction| step_of(image, instruction))
        .collect()
}

fn resolve_into_element(image: &MainImage, keyed: usize) -> Option<usize> {
    pick_into_element(&steps_until_return(image, keyed), |inner| {
        steps_until_return(image, inner)
    })
}

fn lea_target(image: &MainImage, site: usize) -> Option<usize> {
    let instruction = decode(image, site, 15).into_iter().next()?;

    (instruction.mnemonic() == Mnemonic::Lea && instruction.is_ip_rel_memory_operand())
        .then(|| instruction.ip_rel_memory_address() as usize)
}

static KIT: OnceLock<ViewKit> = OnceLock::new();
static PLUGINS: Mutex<Option<Listing>> = Mutex::new(None);
static TEXTS: Mutex<Option<HashMap<String, &'static RowText>>> = Mutex::new(None);
static QUERY: Mutex<String> = Mutex::new(String::new());
static SEARCH_ORIGINAL: AtomicUsize = AtomicUsize::new(0);
static HEADINGS: Mutex<Option<HashMap<String, (&'static str, &'static str)>>> = Mutex::new(None);
static IDS: Mutex<Option<HashMap<String, &'static str>>> = Mutex::new(None);
static OPEN: Mutex<Option<String>> = Mutex::new(None);
static LINKS_READY: AtomicBool = AtomicBool::new(false);
static WINDOW: AtomicUsize = AtomicUsize::new(0);
static REFRESH: AtomicUsize = AtomicUsize::new(0);
static LISTING_REQUESTED: AtomicBool = AtomicBool::new(false);
static PROVIDER_DATA: u8 = 1;

pub fn kit() -> Option<ViewKit> {
    KIT.get().copied()
}

pub fn install_kit(kit: ViewKit) {
    let _ = KIT.set(kit);
}

pub fn provider(role: Role) -> Option<(usize, usize)> {
    KIT.get()?;

    let build: extern "C-unwind" fn() -> usize = match role {
        Role::Combined => build_combined,
        Role::Plugins => build_plugins,
        Role::Themes => build_themes,
        Role::About => build_about,
    };

    Some((
        &PROVIDER_DATA as *const u8 as usize,
        build as *const () as usize,
    ))
}

#[repr(C)]
pub struct MessageDefault {
    text: *const u8,
    len: usize,
    tag: u64,
    reserved: u64,
}

const STATIC_TEXT_TAG: u64 = 1;

const BORROWED_TEXT: usize = usize::MAX;

struct GridCell {
    checked: bool,
    text: &'static RowText,
}

#[repr(C)]
struct MessageArgument {
    name: *const u8,
    name_len: usize,
    value: [usize; 3],
}

#[repr(C)]
struct Shared<T> {
    strong: usize,
    weak: usize,
    value: T,
}

#[repr(C)]
struct ToggleVtable {
    drop_in_place: extern "C" fn(*mut usize),
    size: usize,
    align: usize,
    call_once: Toggle,
    call_mut: Toggle,
    call: Toggle,
}

type Toggle = extern "C-unwind" fn(*const usize, u8, *mut c_void, *mut c_void);

extern "C" fn keep(_: *mut usize) {}

static TOGGLE_VTABLE: ToggleVtable = ToggleVtable {
    drop_in_place: keep,
    size: size_of::<usize>(),
    align: align_of::<usize>(),
    call_once: toggle,
    call_mut: toggle,
    call: toggle,
};

static INJECT_VTABLE: ToggleVtable = ToggleVtable {
    drop_in_place: keep,
    size: size_of::<usize>(),
    align: align_of::<usize>(),
    call_once: flip_inject,
    call_mut: flip_inject,
    call: flip_inject,
};

static SETTING_VTABLE: ToggleVtable = ToggleVtable {
    drop_in_place: keep,
    size: size_of::<usize>(),
    align: align_of::<usize>(),
    call_once: flip_setting,
    call_mut: flip_setting,
    call: flip_setting,
};

static VALUE_VTABLE: ToggleVtable = ToggleVtable {
    drop_in_place: keep,
    size: size_of::<usize>(),
    align: align_of::<usize>(),
    call_once: pick_value,
    call_mut: pick_value,
    call: pick_value,
};

struct SettingTarget {
    plugin: String,
    key: String,
}

struct ValueTarget {
    plugin: String,
    key: String,
    value: Value,
    send_when: bool,
}

struct RowText {
    switch_id: &'static str,
    row_id: &'static str,
    name_key: &'static str,
    name: &'static str,
    description_key: &'static str,
    description: &'static str,
    links: &'static [(&'static str, &'static str)],
    handler: usize,
}

fn leak(text: String) -> &'static str {
    Box::leak(text.into_boxed_str())
}

pub fn static_id(text: String) -> &'static str {
    let mut ids = IDS.lock();

    let ids = ids.get_or_insert_with(HashMap::new);

    if let Some(known) = ids.get(&text) {
        return known;
    }

    let leaked = leak(text.clone());

    ids.insert(text, leaked);

    leaked
}

pub fn message_hash(key: &str) -> u64 {
    key.bytes().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
    })
}

pub fn message_key(plugin: &str, part: &str) -> String {
    let id: String = plugin
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_uppercase()
            } else {
                '_'
            }
        })
        .collect();

    format!("VIBECORD_PLUGIN_{id}_{part}")
}

struct RowSpec {
    cache_key: String,
    switch_id: String,
    row_id: String,
    name_key: String,
    name: String,
    description_key: String,
    description: String,
    links: Vec<(&'static str, String)>,
}

impl RowSpec {
    fn plugin(plugin: &PluginView) -> Self {
        let linked = links_ready();

        Self {
            cache_key: format!("card/{}", plugin.id),
            switch_id: format!("vibecord-switch-{}", plugin.id),
            row_id: format!("vibecord-plugin-{}", plugin.id),
            name_key: message_key(&plugin.id, "NAME"),
            name: plugin.name.clone(),
            description_key: message_key(&plugin.id, "CARD_DESCRIPTION"),
            description: page_model::card_description(plugin, linked),
            links: vec![(SETTINGS_ARGUMENT, PageLink::Plugin(plugin.id.clone()).url())],
        }
    }

    fn opened(plugin: &PluginView) -> Self {
        Self {
            cache_key: format!("open/{}", plugin.id),
            switch_id: format!("vibecord-switch-{}", plugin.id),
            row_id: format!("vibecord-open-{}", plugin.id),
            name_key: message_key(&plugin.id, "NAME"),
            name: plugin.name.clone(),
            description_key: message_key(&plugin.id, "OPEN_DESCRIPTION"),
            description: page_model::open_description(
                plugin,
                links_ready() && !back_row_available(),
                text_fields_ready(),
            ),
            links: vec![(BACK_ARGUMENT, PageLink::Plugins.url())],
        }
    }

    fn inject() -> Self {
        Self {
            cache_key: INJECT_CACHE_KEY.to_owned(),
            switch_id: "vibecord-switch-inject".to_owned(),
            row_id: "vibecord-inject".to_owned(),
            name_key: "VIBECORD_INJECT_NAME".to_owned(),
            name: "In-client integration".to_owned(),
            description_key: "VIBECORD_INJECT_DESCRIPTION".to_owned(),
            description: page_model::inject_description(links_ready()),
            links: vec![
                (CONFIG_ARGUMENT, PageLink::OpenConfig.url()),
                (DATA_ARGUMENT, PageLink::OpenData.url()),
            ],
        }
    }

    fn setting(plugin: &PluginView, setting: &SettingView) -> Self {
        let part = setting_part(&setting.key);

        Self {
            cache_key: format!("{}/{}", plugin.id, setting.key),
            switch_id: format!("vibecord-switch-{}-{}", plugin.id, setting.key),
            row_id: format!("vibecord-setting-{}-{}", plugin.id, setting.key),
            name_key: message_key(&plugin.id, &format!("{part}_NAME")),
            name: setting_label(&setting.key),
            description_key: message_key(&plugin.id, &format!("{part}_DESCRIPTION")),
            description: page_model::rich_escape(&setting.description),
            links: Vec::new(),
        }
    }
}

impl RowSpec {
    fn option(plugin: &PluginView, setting: &SettingView, option: &str) -> Self {
        let part = format!("{}_{}", setting_part(&setting.key), setting_part(option));

        Self {
            cache_key: format!("{}/{}/{option}", plugin.id, setting.key),
            switch_id: format!("vibecord-switch-{}-{}-{option}", plugin.id, setting.key),
            row_id: format!("vibecord-setting-{}-{}-{option}", plugin.id, setting.key),
            name_key: message_key(&plugin.id, &format!("{part}_NAME")),
            name: page_model::option_label(setting, option),
            description_key: message_key(&plugin.id, &format!("{part}_DESCRIPTION")),
            description: page_model::rich_escape(&setting.description),
            links: Vec::new(),
        }
    }

    fn multi_option(
        plugin: &PluginView,
        setting: &SettingView,
        option: &MultiChoiceOption,
        selected: bool,
        state: &str,
    ) -> Self {
        let part = format!(
            "{}_{}",
            setting_part(&setting.key),
            setting_part(&option.value)
        );

        Self {
            cache_key: format!(
                "{}/{}/{}/{:016X}",
                plugin.id,
                setting.key,
                option.value,
                message_hash(state)
            ),
            switch_id: format!(
                "vibecord-switch-{}-{}-{}",
                plugin.id, setting.key, option.value
            ),
            row_id: format!(
                "vibecord-setting-{}-{}-{}",
                plugin.id, setting.key, option.value
            ),
            name_key: message_key(&plugin.id, &format!("{part}_NAME")),
            name: format!("{}: {}", setting_label(&setting.key), option.label),
            description_key: message_key(&plugin.id, &format!("{part}_DESCRIPTION")),
            description: format!(
                "{} {}",
                page_model::rich_escape(&setting.description),
                if selected {
                    "Selected."
                } else {
                    "Not selected."
                }
            ),
            links: Vec::new(),
        }
    }

    fn multi_all(plugin: &PluginView, setting: &SettingView, selected: bool, state: &str) -> Self {
        let part = format!("{}_ALL", setting_part(&setting.key));

        Self {
            cache_key: format!(
                "{}/{}/all/{:016X}",
                plugin.id,
                setting.key,
                message_hash(state)
            ),
            switch_id: format!("vibecord-switch-{}-{}-all", plugin.id, setting.key),
            row_id: format!("vibecord-setting-{}-{}-all", plugin.id, setting.key),
            name_key: message_key(&plugin.id, &format!("{part}_NAME")),
            name: format!("{}: All", setting_label(&setting.key)),
            description_key: message_key(&plugin.id, &format!("{part}_DESCRIPTION")),
            description: format!(
                "{} {}",
                page_model::rich_escape(&setting.description),
                if selected {
                    "Selected."
                } else {
                    "Not selected."
                }
            ),
            links: Vec::new(),
        }
    }

    fn number(plugin: &PluginView, setting: &SettingView, row: NumberRow) -> Self {
        let value = setting.value.as_i64().unwrap_or_default();
        let part = format!("{}_{}", setting_part(&setting.key), value.unsigned_abs());

        Self {
            cache_key: format!("{}/{}", plugin.id, setting.key),
            switch_id: format!("vibecord-switch-{}-{}", plugin.id, setting.key),
            row_id: format!("vibecord-setting-{}-{}", plugin.id, setting.key),
            name_key: message_key(&plugin.id, &format!("{part}_NAME")),
            name: row.label,
            description_key: message_key(&plugin.id, &format!("{part}_DESCRIPTION")),
            description: row.description,
            links: row
                .links
                .into_iter()
                .map(|link| {
                    let url = PageLink::SetNumber {
                        plugin: plugin.id.clone(),
                        key: setting.key.clone(),
                        value: link.value,
                    }
                    .url();

                    (link.argument, url)
                })
                .collect(),
        }
    }
}

impl RowSpec {
    fn text(plugin: &PluginView, setting: &SettingView, row: TextRow) -> Self {
        let value = setting.value.as_str().unwrap_or_default();
        let part = format!(
            "{}_{:016X}",
            setting_part(&setting.key),
            message_hash(value)
        );

        Self {
            cache_key: format!("{}/{}", plugin.id, setting.key),
            switch_id: format!("vibecord-switch-{}-{}", plugin.id, setting.key),
            row_id: format!("vibecord-setting-{}-{}", plugin.id, setting.key),
            name_key: message_key(&plugin.id, &format!("{part}_NAME")),
            name: row.label,
            description_key: message_key(&plugin.id, &format!("{part}_DESCRIPTION")),
            description: row.description,
            links: Vec::new(),
        }
    }
}

fn multi_choice_selected(raw: &str, options: &[MultiChoiceOption]) -> Vec<bool> {
    if raw.trim().eq_ignore_ascii_case("all") {
        return vec![true; options.len()];
    }

    let tokens: Vec<String> = raw
        .split(',')
        .map(str::trim)
        .filter(|token| !token.is_empty())
        .map(str::to_ascii_uppercase)
        .collect();

    options
        .iter()
        .map(|option| {
            let value = option.value.to_ascii_uppercase();

            tokens
                .iter()
                .any(|token| value == *token || value.starts_with(token))
        })
        .collect()
}

fn multi_choice_toggled(raw: &str, options: &[MultiChoiceOption], index: usize) -> String {
    let mut selected = multi_choice_selected(raw, options);

    if let Some(entry) = selected.get_mut(index) {
        *entry = !*entry;
    }

    options
        .iter()
        .zip(selected)
        .filter_map(|(option, selected)| selected.then_some(option.value.as_str()))
        .collect::<Vec<_>>()
        .join(",")
}

fn multi_choice_all_toggled(raw: &str, options: &[MultiChoiceOption]) -> String {
    let selected = multi_choice_selected(raw, options);

    if !options.is_empty() && selected.iter().all(|selected| *selected) {
        String::new()
    } else {
        "all".to_owned()
    }
}

fn text_fields_ready() -> bool {
    KIT.get().is_some_and(|kit| kit.text_field.is_some())
}

fn save_text(plugin: &str, key: &str, text: String) {
    send_value(plugin, key, Value::String(text));
}

fn setting_part(key: &str) -> String {
    let key: String = key
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_uppercase()
            } else {
                '_'
            }
        })
        .collect();

    format!("SETTING_{key}")
}

fn row_text(spec: RowSpec, handler_value: impl FnOnce() -> usize) -> &'static RowText {
    let mut texts = TEXTS.lock();

    let texts = texts.get_or_insert_with(HashMap::new);

    if let Some(known) = texts.get(&spec.cache_key)
        && known.name == spec.name
        && known.description == spec.description
    {
        return known;
    }

    let handler = Box::leak(Box::new(Shared {
        strong: SHARED_FOREVER,
        weak: SHARED_FOREVER,
        value: handler_value(),
    }));

    let text: &'static RowText = Box::leak(Box::new(RowText {
        switch_id: leak(spec.switch_id),
        row_id: leak(spec.row_id),
        name_key: leak(spec.name_key),
        name: leak(spec.name),
        description_key: leak(spec.description_key),
        description: leak(spec.description),
        links: Box::leak(
            spec.links
                .into_iter()
                .map(|(name, url)| (name, leak(url)))
                .collect(),
        ),
        handler: handler as *mut Shared<usize> as usize,
    }));

    texts.insert(spec.cache_key, text);

    text
}

fn plugin_row(index: usize, plugin: &PluginView) -> &'static RowText {
    row_text(RowSpec::plugin(plugin), || index)
}

fn opened_row(index: usize, plugin: &PluginView) -> &'static RowText {
    row_text(RowSpec::opened(plugin), || index)
}

fn inject_row() -> &'static RowText {
    row_text(RowSpec::inject(), || 0)
}

pub fn links_ready() -> bool {
    LINKS_READY.load(Ordering::Acquire)
}

pub fn enable_links() {
    LINKS_READY.store(true, Ordering::Release);
}

pub fn install_refresh(refresh: usize) {
    REFRESH.store(refresh, Ordering::Release);
}

type Refresh = extern "C-unwind" fn(*mut c_void);

pub fn refresh_window(window: *mut c_void) {
    let refresh = REFRESH.load(Ordering::Acquire);

    if refresh != 0 && !window.is_null() {
        function::<Refresh>(refresh)(window);
    }
}

fn back_row_available() -> bool {
    KIT.get().is_some_and(|kit| kit.flex.is_some()) && silent_typing_button::back_button_available()
}

pub fn close_plugin(window: *mut c_void) {
    *OPEN.lock() = None;

    refresh_window(window);
}

pub fn redraw() {
    let refresh = REFRESH.load(Ordering::Acquire);
    let window = WINDOW.load(Ordering::Acquire);

    if refresh != 0 && window != 0 {
        function::<Refresh>(refresh)(window as *mut c_void);
    }
}

fn open_path(path: &std::path::Path) {
    let spawned = Command::new(OPENER)
        .arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();

    match spawned {
        Ok(mut child) => {
            std::thread::spawn(move || child.wait());
        }
        Err(error) => {
            warn!(%error, path = %path.display(), "opening a path from the vibecord page failed")
        }
    }
}

pub fn follow(url: &str) -> bool {
    let Some(link) = PageLink::parse(url) else {
        return false;
    };

    match link {
        PageLink::Plugins => *OPEN.lock() = None,
        PageLink::Plugin(id) => *OPEN.lock() = Some(id),
        PageLink::OpenConfig => {
            if let Some(about) = about() {
                open_path(&about.config_file);
            }
        }
        PageLink::OpenData => {
            if let Some(about) = about() {
                open_path(&about.data_dir);
            }
        }
        PageLink::SetNumber { plugin, key, value } => send_value(&plugin, &key, Value::from(value)),
    }

    true
}

fn setting_row(plugin: &PluginView, setting: &SettingView) -> &'static RowText {
    row_text(RowSpec::setting(plugin, setting), || {
        let target = Box::leak(Box::new(SettingTarget {
            plugin: plugin.id.clone(),
            key: setting.key.clone(),
        }));

        target as *const SettingTarget as usize
    })
}

fn value_row(
    spec: RowSpec,
    plugin: &PluginView,
    key: &str,
    value: Value,
    send_when: bool,
) -> &'static RowText {
    row_text(spec, || {
        let target = Box::leak(Box::new(ValueTarget {
            plugin: plugin.id.clone(),
            key: key.to_owned(),
            value,
            send_when,
        }));

        target as *const ValueTarget as usize
    })
}

pub fn switch_settings(plugin: &PluginView) -> impl Iterator<Item = (&SettingView, bool)> {
    plugin
        .settings
        .iter()
        .filter(|_| plugin.enabled)
        .filter(|setting| setting.kind == SettingKindView::Bool)
        .filter_map(|setting| Some((setting, setting.value.as_bool()?)))
}

pub struct Listed<'a> {
    pub index: usize,
    pub plugin: &'a PluginView,
    pub settings: Vec<(&'a SettingView, bool)>,
}

fn mentions(text: &str, needle: &str) -> bool {
    text.to_lowercase().contains(needle)
}

fn setting_mentions(setting: &SettingView, needle: &str) -> bool {
    mentions(&setting_label(&setting.key), needle)
        || mentions(&setting.key, needle)
        || mentions(&setting.description, needle)
}

pub fn listed<'a>(plugins: &'a [PluginView], query: &str) -> Vec<Listed<'a>> {
    let needle = query.trim().to_lowercase();

    let mut shown: Vec<Listed<'a>> = plugins
        .iter()
        .enumerate()
        .filter_map(|(index, plugin)| {
            let settings: Vec<(&SettingView, bool)> = switch_settings(plugin).collect();

            let named = needle.is_empty()
                || [&plugin.name, &plugin.id, &plugin.description]
                    .iter()
                    .any(|text| mentions(text, &needle));

            if named {
                return Some(Listed {
                    index,
                    plugin,
                    settings,
                });
            }

            plugin
                .settings
                .iter()
                .any(|setting| setting_mentions(setting, &needle))
                .then(|| Listed {
                    index,
                    plugin,
                    settings: settings
                        .into_iter()
                        .filter(|(setting, _)| setting_mentions(setting, &needle))
                        .collect(),
                })
        })
        .collect();

    shown.sort_by_cached_key(|listed| listed.plugin.name.to_lowercase());

    shown
}

pub fn query() -> String {
    QUERY.lock().clone()
}

pub fn searching() -> bool {
    !QUERY.lock().trim().is_empty()
}

pub fn search_lists_vibecord() -> bool {
    let query = QUERY.lock().clone();

    if query.trim().is_empty() {
        return true;
    }

    let found = PLUGINS
        .lock()
        .as_ref()
        .map(|listing| !listed(&listing.plugins, &query).is_empty());

    found.unwrap_or_else(|| {
        list_in_background();
        true
    })
}

fn list_in_background() {
    if LISTING_REQUESTED.swap(true, Ordering::AcqRel) {
        return;
    }

    let spawned = std::thread::Builder::new()
        .name(LISTING_THREAD.into())
        .spawn(|| {
            plugins();
            LISTING_REQUESTED.store(false, Ordering::Release);
        });

    if let Err(error) = spawned {
        warn!(%error, "starting the plugin listing for the settings search failed");
        LISTING_REQUESTED.store(false, Ordering::Release);
    }
}

pub fn plugins_heading(plugins: &[PluginView], shown: usize, query: &str) -> String {
    let query = query.trim();

    if query.is_empty() {
        let on = plugins.iter().filter(|plugin| plugin.enabled).count();

        return format!("Plugins · {on} of {} on", plugins.len());
    }

    match shown {
        0 => format!("No plugins match “{query}”"),
        1 => format!("1 plugin matches “{query}”"),
        shown => format!("{shown} plugins match “{query}”"),
    }
}

pub fn settings_heading(plugin: &PluginView) -> String {
    format!("{} settings", plugin.name)
}

fn fetch_listing() -> Option<Listing> {
    let mut client = Client::from_env(CONTROL_TIMEOUT)
        .inspect_err(|error| warn!(%error, "the vibecord page could not reach the control socket"))
        .ok()?;

    let plugins = client
        .plugins()
        .inspect_err(|error| warn!(%error, "listing plugins for the vibecord page failed"))
        .ok()?;

    plugin_switches::learn(&plugins);

    let about = client
        .about()
        .inspect_err(|error| warn!(%error, "asking the control socket about vibecord failed"))
        .ok();

    Some(Listing {
        plugins,
        about,
        fetched: Instant::now(),
    })
}

struct Listing {
    plugins: Vec<PluginView>,
    about: Option<AboutView>,
    fetched: Instant,
}

fn about() -> Option<AboutView> {
    PLUGINS
        .lock()
        .as_ref()
        .and_then(|listing| listing.about.clone())
}

fn plugins() -> Vec<PluginView> {
    let mut cached = PLUGINS.lock();

    let stale = cached
        .as_ref()
        .is_none_or(|listing| listing.fetched.elapsed() >= PLUGINS_FRESH_FOR);

    if stale && let Some(listing) = fetch_listing() {
        *cached = Some(listing);
    }

    cached
        .as_ref()
        .map(|listing| listing.plugins.clone())
        .unwrap_or_default()
}

fn set_enabled(index: usize, enabled: bool) {
    let Some(plugin) = PLUGINS
        .lock()
        .as_ref()
        .and_then(|listing| listing.plugins.get(index))
        .map(|plugin| plugin.id.clone())
    else {
        return;
    };

    let answer = Client::from_env(CONTROL_TIMEOUT).and_then(|mut client| {
        client.send(&Request::SetEnabled {
            plugin: plugin.clone(),
            enabled,
        })
    });

    match answer {
        Ok(Response::Changed { plugin: view, .. }) => replace_plugin(view),
        Ok(other) => warn!(
            plugin,
            answer = other.name(),
            "the control socket refused a toggle"
        ),
        Err(error) => warn!(plugin, %error, "toggling a plugin from the vibecord page failed"),
    }
}

fn replace_plugin(view: PluginView) {
    plugin_switches::learn_one(&view);

    if let Some(slot) = PLUGINS.lock().as_mut().and_then(|listing| {
        listing
            .plugins
            .iter_mut()
            .find(|plugin| plugin.id == view.id)
    }) {
        *slot = view;
    }
}

fn send_value(plugin: &str, key: &str, value: Value) {
    let answer = Client::from_env(CONTROL_TIMEOUT).and_then(|mut client| {
        client.send(&Request::SetValue {
            plugin: plugin.to_owned(),
            key: key.to_owned(),
            value,
        })
    });

    match answer {
        Ok(Response::Changed { plugin, .. }) => replace_plugin(plugin),
        Ok(other) => warn!(
            plugin,
            key,
            answer = other.name(),
            "the control socket refused a setting change"
        ),
        Err(error) => warn!(
            plugin,
            key,
            %error,
            "changing a setting from the vibecord page failed"
        ),
    }
}

fn set_setting(target: &SettingTarget, checked: bool) {
    send_value(&target.plugin, &target.key, Value::Bool(checked));
}

extern "C-unwind" fn pick_value(
    target: *const usize,
    checked: u8,
    _window: *mut c_void,
    _cx: *mut c_void,
) {
    let target = unsafe { &*(*target as *const ValueTarget) };

    if (checked != 0) == target.send_when {
        let _ = catch_unwind(AssertUnwindSafe(|| {
            text_field::forget(&target.plugin, &target.key);
            send_value(&target.plugin, &target.key, target.value.clone())
        }));
    }
}

extern "C-unwind" fn flip_setting(
    target: *const usize,
    checked: u8,
    _window: *mut c_void,
    _cx: *mut c_void,
) {
    let target = unsafe { &*(*target as *const SettingTarget) };

    let _ = catch_unwind(AssertUnwindSafe(|| set_setting(target, checked != 0)));
}

fn set_inject(enabled: bool) {
    let answer =
        Client::from_env(CONTROL_TIMEOUT).and_then(|mut client| client.set_inject(enabled));

    match answer {
        Ok((about, saved)) => {
            if let Saved::SessionOnly { detail } = saved {
                warn!(detail, "the in-client switch could not be saved");
            }

            if let Some(listing) = PLUGINS.lock().as_mut() {
                listing.about = Some(about);
            }
        }
        Err(error) => warn!(%error, "changing the in-client switch from the vibecord page failed"),
    }
}

extern "C-unwind" fn flip_inject(
    _value: *const usize,
    checked: u8,
    _window: *mut c_void,
    _cx: *mut c_void,
) {
    let _ = catch_unwind(AssertUnwindSafe(|| set_inject(checked != 0)));
}

extern "C-unwind" fn toggle(
    index: *const usize,
    checked: u8,
    _window: *mut c_void,
    _cx: *mut c_void,
) {
    let index = unsafe { *index };

    let _ = catch_unwind(AssertUnwindSafe(|| set_enabled(index, checked != 0)));
}

#[repr(C, align(16))]
struct Scratch([u8; SCRATCH_BYTES]);

impl Scratch {
    fn new() -> Box<Self> {
        Box::new(Self([0; SCRATCH_BYTES]))
    }

    fn at(&mut self) -> *mut u8 {
        self.0.as_mut_ptr()
    }
}

type Make = extern "C-unwind" fn(*mut u8, *const c_void) -> *mut u8;
type Restyle = extern "C-unwind" fn(*mut u8, *mut u8) -> *mut u8;
type NewSwitch = extern "C-unwind" fn(*mut u8, *const u8, usize, bool) -> *mut u8;
type Translate =
    extern "C-unwind" fn(*mut u8, *const u8, usize, u64, *const MessageDefault) -> *mut u8;
type RichTranslate = extern "C-unwind" fn(
    *mut u8,
    *const u8,
    usize,
    u64,
    *const MessageDefault,
    *const MessageArgument,
    usize,
) -> *mut u8;
type FieldBuilder = extern "C-unwind" fn(*mut u8, *const Handle) -> *mut u8;
type FieldId = extern "C-unwind" fn(*mut u8, *mut u8, *const u8, usize) -> *mut u8;
type Combine = extern "C-unwind" fn(*mut u8, *mut u8, *mut u8) -> *mut u8;
type Keyed = extern "C-unwind" fn(*mut u8, *const u8, usize, *mut u8, *mut c_void) -> *mut u8;

pub fn static_default(text: &'static str) -> MessageDefault {
    MessageDefault {
        text: text.as_ptr(),
        len: text.len(),
        tag: STATIC_TEXT_TAG,
        reserved: 0,
    }
}

fn function<T: Copy>(address: usize) -> T {
    assert_eq!(size_of::<T>(), size_of::<usize>());

    unsafe { std::mem::transmute_copy::<usize, T>(&address) }
}

struct Page {
    kit: ViewKit,
    app: *mut c_void,
    window: *mut c_void,
    column: Box<Scratch>,
    next: Box<Scratch>,
    switch: Box<Scratch>,
    text: Box<Scratch>,
    labelled: Box<Scratch>,
    described: Box<Scratch>,
    element: Box<Scratch>,
    keyed: Box<Scratch>,
}

impl Page {
    fn new(kit: ViewKit, app: *mut c_void, window: *mut c_void) -> Self {
        Self {
            kit,
            app,
            window,
            column: Scratch::new(),
            next: Scratch::new(),
            switch: Scratch::new(),
            text: Scratch::new(),
            labelled: Scratch::new(),
            described: Scratch::new(),
            element: Scratch::new(),
            keyed: Scratch::new(),
        }
    }

    fn translate(&mut self, key: &'static str, text: &'static str) {
        function::<Translate>(self.kit.translate)(
            self.text.at(),
            key.as_ptr(),
            key.len(),
            message_hash(key),
            &static_default(text),
        );
    }

    fn translate_rich(
        &mut self,
        key: &'static str,
        text: &'static str,
        links: &'static [(&'static str, &'static str)],
    ) {
        let arguments: Vec<MessageArgument> = links
            .iter()
            .map(|(name, url)| MessageArgument {
                name: name.as_ptr(),
                name_len: name.len(),
                value: [BORROWED_TEXT, url.as_ptr() as usize, url.len()],
            })
            .collect();

        let pointer = if arguments.is_empty() {
            std::ptr::NonNull::<MessageArgument>::dangling().as_ptr()
        } else {
            arguments.as_ptr()
        };

        function::<RichTranslate>(self.kit.picks.rich_translate)(
            self.text.at(),
            key.as_ptr(),
            key.len(),
            message_hash(key),
            &static_default(text),
            pointer,
            arguments.len(),
        );
    }

    fn open_column(&mut self) {
        let picks = self.kit.picks;

        function::<Make>(picks.div)(self.next.at(), picks.location as *const c_void);
        function::<Restyle>(picks.column[0])(self.column.at(), self.next.at());
        function::<Restyle>(picks.column[1])(self.next.at(), self.column.at());
        std::mem::swap(&mut self.column, &mut self.next);
    }

    fn make_row(
        &mut self,
        checked: bool,
        text: &'static RowText,
        vtable: &'static ToggleVtable,
    ) -> Box<Scratch> {
        let picks = self.kit.picks;

        function::<NewSwitch>(picks.switch)(
            self.switch.at(),
            text.switch_id.as_ptr(),
            text.switch_id.len(),
            checked,
        );

        self.translate(text.name_key, text.name);
        function::<Combine>(picks.label)(self.labelled.at(), self.switch.at(), self.text.at());

        self.translate_rich(text.description_key, text.description, text.links);
        function::<Combine>(picks.description)(
            self.described.at(),
            self.labelled.at(),
            self.text.at(),
        );

        unsafe {
            let slot = self.described.at().add(self.kit.click_slot).cast::<usize>();

            slot.write_unaligned(text.handler);
            slot.add(1)
                .write_unaligned(vtable as *const ToggleVtable as usize);
        }

        let mut element = Scratch::new();

        function::<Restyle>(picks.row_element)(element.at(), self.described.at());

        element
    }

    fn keyed(&mut self, id: &'static str, element: &mut Scratch) {
        function::<Keyed>(self.kit.picks.keyed)(
            self.keyed.at(),
            id.as_ptr(),
            id.len(),
            element.at(),
            self.app,
        );
    }

    fn append(&mut self, id: &'static str, element: &mut Scratch) {
        self.keyed(id, element);
        function::<Combine>(self.kit.picks.child)(
            self.next.at(),
            self.column.at(),
            self.keyed.at(),
        );
        std::mem::swap(&mut self.column, &mut self.next);
    }

    fn add_row(&mut self, checked: bool, text: &'static RowText, vtable: &'static ToggleVtable) {
        let mut element = self.make_row(checked, text, vtable);

        self.append(text.row_id, &mut element);
    }

    fn empty_div(&mut self) -> Box<Scratch> {
        let picks = self.kit.picks;
        let mut element = Scratch::new();

        function::<Make>(picks.div)(element.at(), picks.location as *const c_void);

        element
    }

    fn add_grid_row(
        &mut self,
        flex: CellSetters,
        into_element: usize,
        id: &'static str,
        cells: &[GridCell],
    ) {
        let picks = self.kit.picks;

        let mut spare = self.empty_div();
        let mut row = Scratch::new();

        function::<Restyle>(picks.column[0])(row.at(), spare.at());

        for (index, padding) in GRID_CELL_PADDING.into_iter().enumerate() {
            let mut element = match cells.get(index) {
                Some(cell) => self.make_row(cell.checked, cell.text, &TOGGLE_VTABLE),
                None => self.empty_div(),
            };

            function::<Restyle>(flex.overflow_hidden)(spare.at(), element.at());
            function::<Restyle>(flex.full_width)(element.at(), spare.at());
            function::<Restyle>(flex.gutter)(spare.at(), element.at());
            std::mem::swap(&mut element, &mut spare);
            flex.padding.write_rems(element.at(), padding);
            function::<Restyle>(into_element)(self.keyed.at(), element.at());
            function::<Combine>(picks.child)(spare.at(), row.at(), self.keyed.at());
            std::mem::swap(&mut row, &mut spare);
        }

        self.append(id, &mut row);
    }

    fn add_heading_with_back(&mut self, heading: Heading, text: &str) {
        let Some(flex) = self.kit.flex else {
            self.add_heading(heading, text);
            return;
        };

        let mut button = Scratch::new();

        if !silent_typing_button::back_button(button.at()) {
            self.add_heading(heading, text);
            return;
        }

        let picks = self.kit.picks;
        let (key, text) = heading_text(text);

        let mut first = self.empty_div();
        let mut second = Scratch::new();
        let mut wrapped = Scratch::new();

        function::<Restyle>(flex.gutter)(second.at(), first.at());
        flex.padding
            .write_rems(second.at(), [0.0, BACK_GAP_REMS, 0.0, 0.0]);
        function::<Combine>(picks.child)(first.at(), second.at(), button.at());
        function::<Restyle>(self.kit.into_any)(wrapped.at(), first.at());

        let mut row = self.empty_div();

        function::<Restyle>(picks.column[0])(second.at(), row.at());
        function::<Combine>(picks.child)(row.at(), second.at(), wrapped.at());

        self.translate(key, text);
        function::<Restyle>(heading.make)(self.element.at(), self.text.at());
        function::<Combine>(heading.append)(second.at(), row.at(), self.element.at());

        self.append(BACK_ROW_ID, &mut second);
    }

    fn add_heading(&mut self, heading: Heading, text: &str) {
        let (key, text) = heading_text(text);

        self.translate(key, text);
        function::<Restyle>(heading.make)(self.element.at(), self.text.at());
        function::<Combine>(heading.append)(self.next.at(), self.column.at(), self.element.at());
        std::mem::swap(&mut self.column, &mut self.next);
    }

    fn add_spaced_heading(&mut self, text: &str) {
        let Some(heading) = self.kit.heading else {
            return;
        };

        self.add_heading(heading, SECTION_SPACER);
        self.add_heading(heading, text);
    }

    fn add_settings(&mut self, listed: &Listed) {
        for (setting, checked) in &listed.settings {
            self.add_row(
                *checked,
                setting_row(listed.plugin, setting),
                &SETTING_VTABLE,
            );
        }
    }

    fn add_setting(&mut self, plugin: &PluginView, setting: &SettingView) {
        match &setting.kind {
            SettingKindView::Bool => {
                if let Some(checked) = setting.value.as_bool() {
                    self.add_row(checked, setting_row(plugin, setting), &SETTING_VTABLE);
                }
            }
            SettingKindView::Choice { options } => {
                for option in options {
                    let spec = RowSpec::option(plugin, setting, option);
                    let value = Value::String(option.clone());
                    let checked = setting.value == value;

                    let text = value_row(spec, plugin, &setting.key, value, true);

                    self.add_row(checked, text, &VALUE_VTABLE);
                }
            }
            SettingKindView::Integer { default, .. } => {
                let Some(row) = page_model::number_row(setting, links_ready()) else {
                    return;
                };
                let checked = setting.value.as_i64() != Some(*default);

                let spec = RowSpec::number(plugin, setting, row);
                let text = value_row(spec, plugin, &setting.key, Value::from(*default), false);

                self.add_row(checked, text, &VALUE_VTABLE);
            }
            SettingKindView::Text { .. } => self.add_text(plugin, setting),
            SettingKindView::MultiChoice { options, .. } => {
                self.add_multi_choice(plugin, setting, options);
            }
        }
    }

    fn add_multi_choice(
        &mut self,
        plugin: &PluginView,
        setting: &SettingView,
        options: &[MultiChoiceOption],
    ) {
        let current = setting.value.as_str().unwrap_or_default();
        let selected = multi_choice_selected(current, options);
        let all_selected = !options.is_empty() && selected.iter().all(|selected| *selected);
        let all_next = multi_choice_all_toggled(current, options);

        let all_spec = RowSpec::multi_all(plugin, setting, all_selected, &all_next);
        let all_text = value_row(
            all_spec,
            plugin,
            &setting.key,
            Value::String(all_next),
            !all_selected,
        );

        self.add_row(all_selected, all_text, &VALUE_VTABLE);

        for (index, option) in options.iter().enumerate() {
            let checked = selected[index];
            let next = multi_choice_toggled(current, options, index);

            let spec = RowSpec::multi_option(plugin, setting, option, checked, &next);
            let text = value_row(spec, plugin, &setting.key, Value::String(next), !checked);

            self.add_row(checked, text, &VALUE_VTABLE);
        }
    }

    fn add_text(&mut self, plugin: &PluginView, setting: &SettingView) {
        let Some(fields) = self.kit.text_field else {
            return;
        };
        let Some(row) = page_model::text_row(setting) else {
            return;
        };

        let handle = text_field::field(
            &fields,
            &plugin.id,
            &setting.key,
            text_field::SETTING_PLACEHOLDER,
            self.app,
            self.window,
        );

        if let Some(typed) = text_field::read(&fields.reader, self.app, &handle) {
            text_field::observe(&plugin.id, &setting.key, typed, save_text);
        }

        let checked = row.changed;
        let default = Value::String(row.default.clone());

        let spec = RowSpec::text(plugin, setting, row);
        let text = value_row(spec, plugin, &setting.key, default, false);

        self.add_row(checked, text, &VALUE_VTABLE);

        let id = static_id(format!("vibecord-text-{}-{}", plugin.id, setting.key));

        self.add_field(fields, id, &handle, TEXT_FIELD_PADDING);
    }

    fn add_search_field(&mut self, field: Option<(TextFieldKit, &Handle)>) {
        if let Some((fields, handle)) = field {
            self.add_field(fields, SEARCH_FIELD_ID, handle, SEARCH_FIELD_PADDING);
        }
    }

    fn plugin_search(&mut self) -> Option<(TextFieldKit, Handle, String)> {
        let fields = self.kit.text_field?;
        let handle = text_field::field(
            &fields,
            SEARCH_FIELD_OWNER,
            SEARCH_FIELD_KEY,
            SEARCH_PLACEHOLDER,
            self.app,
            self.window,
        );

        let typed = text_field::read(&fields.reader, self.app, &handle).unwrap_or_default();

        Some((fields, handle, typed))
    }

    fn add_field(
        &mut self,
        fields: TextFieldKit,
        id: &'static str,
        handle: &Handle,
        padding: [f32; 4],
    ) {
        let mut builder = Scratch::new();
        let mut holder = Scratch::new();

        let mut div = self.empty_div();

        if let Some(flex) = self.kit.flex {
            let mut padded = Scratch::new();

            function::<Restyle>(flex.gutter)(padded.at(), div.at());
            flex.padding.write_rems(padded.at(), padding);
            div = padded;
        }

        match fields.field {
            FieldKind::Plain(plain) => {
                function::<FieldBuilder>(plain.new)(builder.at(), handle);
                function::<Combine>(plain.child)(holder.at(), div.at(), builder.at());
            }
            FieldKind::Search(search) => {
                let mut named = Scratch::new();

                function::<FieldBuilder>(search.builder)(builder.at(), handle);
                function::<FieldId>(search.with_id)(
                    named.at(),
                    builder.at(),
                    id.as_ptr(),
                    id.len(),
                );

                unsafe { named.at().add(search.flag_at).write(1) };

                function::<Combine>(search.child)(holder.at(), div.at(), named.at());
            }
        }

        function::<Restyle>(fields.element)(self.keyed.at(), holder.at());
        function::<Combine>(self.kit.picks.child)(
            self.next.at(),
            self.column.at(),
            self.keyed.at(),
        );
        std::mem::swap(&mut self.column, &mut self.next);
    }

    fn finish(mut self, out: *mut u8) {
        function::<Restyle>(self.kit.into_any)(out, self.column.at());
    }
}

fn heading_text(text: &str) -> (&'static str, &'static str) {
    let mut headings = HEADINGS.lock();

    let headings = headings.get_or_insert_with(HashMap::new);

    if let Some(known) = headings.get(text) {
        return *known;
    }

    let key = leak(format!("VIBECORD_PAGE_HEADING_{:016X}", message_hash(text)));
    let leaked = (key, leak(text.to_owned()));

    headings.insert(text.to_owned(), leaked);

    leaked
}

#[repr(C)]
struct StrParts {
    ptr: *const u8,
    len: usize,
}

type AsStr = extern "C-unwind" fn(*const u8) -> StrParts;

fn read_query(query: SearchQuery, settings: *const u8) -> Option<String> {
    let parts = function::<AsStr>(query.as_str)(unsafe { settings.add(query.offset) });

    if parts.ptr.is_null() || parts.len > QUERY_MAX_LEN {
        return None;
    }

    let bytes = unsafe { std::slice::from_raw_parts(parts.ptr, parts.len) };

    Some(String::from_utf8_lossy(bytes).into_owned())
}

type SearchFn = extern "C-unwind" fn(*mut u8, *const u8, usize, usize, usize, usize) -> *mut u8;

extern "C-unwind" fn search_detour(
    out: *mut u8,
    settings: *const u8,
    cx: usize,
    fourth: usize,
    fifth: usize,
    sixth: usize,
) -> *mut u8 {
    if let Some(search) = KIT.get().and_then(|kit| kit.search)
        && !settings.is_null()
        && let Ok(Some(query)) = catch_unwind(|| read_query(search.query, settings))
    {
        let mut current = QUERY.lock();

        if *current != query {
            *current = query;
            *OPEN.lock() = None;
        }
    }

    let original: SearchFn = function(SEARCH_ORIGINAL.load(Ordering::Acquire));

    original(out, settings, cx, fourth, fifth, sixth)
}

pub unsafe fn install_search(target: *mut u8) -> Result<InlineHook, HookError> {
    unsafe {
        InlineHook::install_with(target, search_detour as *const u8, |trampoline| {
            SEARCH_ORIGINAL.store(trampoline as usize, Ordering::Release);
        })
    }
}

type DrawFn = extern "C-unwind" fn(*mut u8, *mut c_void, *mut c_void, *mut c_void);

extern "C-unwind" fn build_combined() -> usize {
    draw_combined as DrawFn as usize
}

extern "C-unwind" fn build_plugins() -> usize {
    draw_plugins as DrawFn as usize
}

extern "C-unwind" fn build_themes() -> usize {
    draw_themes as DrawFn as usize
}

extern "C-unwind" fn build_about() -> usize {
    draw_about as DrawFn as usize
}

extern "C-unwind" fn draw_combined(
    out: *mut u8,
    view: *mut c_void,
    window: *mut c_void,
    cx: *mut c_void,
) {
    draw(Role::Combined, out, view, window, cx);
}

extern "C-unwind" fn draw_plugins(
    out: *mut u8,
    view: *mut c_void,
    window: *mut c_void,
    cx: *mut c_void,
) {
    draw(Role::Plugins, out, view, window, cx);
}

extern "C-unwind" fn draw_themes(
    out: *mut u8,
    view: *mut c_void,
    window: *mut c_void,
    cx: *mut c_void,
) {
    draw(Role::Themes, out, view, window, cx);
}

extern "C-unwind" fn draw_about(
    out: *mut u8,
    view: *mut c_void,
    window: *mut c_void,
    cx: *mut c_void,
) {
    draw(Role::About, out, view, window, cx);
}

fn draw(role: Role, out: *mut u8, _view: *mut c_void, window: *mut c_void, cx: *mut c_void) {
    let Some(kit) = KIT.get().copied() else {
        return;
    };

    WINDOW.store(window as usize, Ordering::Release);

    let app = unsafe { *cx.cast::<*mut c_void>() };
    let plugins = catch_unwind(plugins).unwrap_or_default();
    let sidebar_query = QUERY.lock().clone();
    let open = OPEN.lock().clone();

    let mut page = Page::new(kit, app, window);

    page.open_column();

    let opened = page_model::shown_plugin(&plugins, open.as_deref()).and_then(|plugin| {
        Some((
            plugins.iter().position(|known| known.id == plugin.id)?,
            plugin,
        ))
    });

    let search = (role == Role::Plugins && kit.heading.is_some() && opened.is_none())
        .then(|| page.plugin_search())
        .flatten();
    let query = match &search {
        Some((_, _, typed)) if !typed.trim().is_empty() => typed.clone(),
        _ => sidebar_query,
    };

    match (role, kit.heading, opened) {
        (Role::Themes, Some(heading), _) => draw_themes_page(&mut page, heading),
        (Role::About, Some(heading), _) => draw_status(&mut page, heading, &plugins),
        (_, None, _) => draw_plain(&mut page, &plugins, &query),
        (_, Some(heading), Some((index, plugin))) => draw_opened(&mut page, heading, index, plugin),
        (Role::Plugins, Some(heading), None) => {
            let field = search.as_ref().map(|(fields, handle, _)| (*fields, handle));

            if query.trim().is_empty() {
                page.add_heading(heading, &plugins_heading(&plugins, plugins.len(), ""));
                page.add_search_field(field);
                draw_grid(&mut page, &plugins);
            } else {
                draw_search(&mut page, heading, &plugins, &query, field);
            }
        }
        (_, Some(heading), None) if !query.trim().is_empty() => {
            draw_search(&mut page, heading, &plugins, &query, None)
        }
        (_, Some(heading), None) => {
            draw_status(&mut page, heading, &plugins);
            page.add_spaced_heading(PLUGINS_HEADING);
            draw_grid(&mut page, &plugins);
        }
    }

    page.finish(out);
}

fn draw_plain(page: &mut Page, plugins: &[PluginView], query: &str) {
    for listed in listed(plugins, query) {
        page.add_row(
            listed.plugin.enabled,
            plugin_row(listed.index, listed.plugin),
            &TOGGLE_VTABLE,
        );
        page.add_settings(&listed);
    }
}

fn draw_opened(page: &mut Page, heading: Heading, index: usize, plugin: &PluginView) {
    page.add_heading_with_back(heading, &settings_heading(plugin));
    page.add_row(plugin.enabled, opened_row(index, plugin), &TOGGLE_VTABLE);

    for setting in &plugin.settings {
        page.add_setting(plugin, setting);
    }
}

fn draw_themes_page(page: &mut Page, heading: Heading) {
    page.add_heading(heading, page_model::THEMES_HEADING);
    page.add_spaced_heading(page_model::THEMES_STUB[0]);

    for line in &page_model::THEMES_STUB[1..] {
        page.add_heading(heading, line);
    }
}

fn draw_status(page: &mut Page, heading: Heading, plugins: &[PluginView]) {
    let about = about();

    page.add_heading(
        heading,
        &page_model::status_heading(about.as_ref(), plugins),
    );

    if let Some(about) = &about {
        page.add_row(about.inject, inject_row(), &INJECT_VTABLE);
    }
}

fn draw_grid(page: &mut Page, plugins: &[PluginView]) {
    let shown = listed(plugins, "");

    let grid = page
        .kit
        .flex
        .zip(page.kit.into_element)
        .filter(|_| links_ready());

    let Some((flex, into_element)) = grid else {
        for listed in &shown {
            page.add_row(
                listed.plugin.enabled,
                plugin_row(listed.index, listed.plugin),
                &TOGGLE_VTABLE,
            );
        }

        for listed in shown.iter().filter(|listed| !listed.settings.is_empty()) {
            page.add_spaced_heading(&settings_heading(listed.plugin));
            page.add_settings(listed);
        }

        return;
    };

    for (number, pair) in shown.chunks(GRID_COLUMNS).enumerate() {
        let cells: Vec<GridCell> = pair
            .iter()
            .map(|listed| GridCell {
                checked: listed.plugin.enabled,
                text: plugin_row(listed.index, listed.plugin),
            })
            .collect();

        page.add_grid_row(
            flex,
            into_element,
            static_id(format!("vibecord-grid-{number}")),
            &cells,
        );
    }
}

fn draw_search(
    page: &mut Page,
    heading: Heading,
    plugins: &[PluginView],
    query: &str,
    field: Option<(TextFieldKit, &Handle)>,
) {
    let shown = listed(plugins, query);

    page.add_heading(heading, &plugins_heading(plugins, shown.len(), query));
    page.add_search_field(field);

    for listed in &shown {
        page.add_row(
            listed.plugin.enabled,
            plugin_row(listed.index, listed.plugin),
            &TOGGLE_VTABLE,
        );
    }

    for listed in shown.iter().filter(|listed| !listed.settings.is_empty()) {
        page.add_spaced_heading(&settings_heading(listed.plugin));
        page.add_settings(listed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOCATION: usize = 0x5000;
    const SWITCH_ID: usize = 0x6000;
    const ROW_ID: usize = 0x6100;
    const TRANSLATE: usize = 0x900;

    fn call(target: usize) -> Step {
        Step::Call {
            target: Some(target),
        }
    }

    fn developer_arm() -> Vec<Step> {
        vec![
            Step::Lea { address: LOCATION },
            call(0x100),
            call(0x101),
            call(0x102),
            call(0x103),
            call(0x104),
            Step::Lea { address: SWITCH_ID },
            call(0x200),
            Step::Lea { address: 0x7000 },
            call(TRANSLATE),
            call(0x202),
            call(0x203),
            call(0x204),
            call(0x205),
            call(0x206),
            call(0x207),
            call(0x208),
            Step::Lea { address: ROW_ID },
            call(0x209),
            call(0x20a),
        ]
    }

    #[test]
    fn picks_the_row_functions_around_the_switch_id() {
        let arm = developer_arm();

        let picks = pick_arm(&arm, SWITCH_ID, TRANSLATE, |address| address == ROW_ID).unwrap();

        assert_eq!(
            picks,
            ArmPicks {
                div: 0x100,
                location: LOCATION,
                column: [0x101, 0x102],
                switch: 0x200,
                label: 0x202,
                rich_translate: 0x204,
                description: 0x205,
                on_click: 0x207,
                row_element: 0x208,
                keyed: 0x209,
                child: 0x20a,
            }
        );
    }

    #[test]
    fn refuses_an_arm_whose_translate_call_moved() {
        let arm = developer_arm();

        assert_eq!(
            pick_arm(&arm, SWITCH_ID, 0x999, |address| address == ROW_ID),
            None
        );
        assert_eq!(pick_arm(&arm, SWITCH_ID, TRANSLATE, |_| false), None);
        assert_eq!(pick_arm(&arm[..12], SWITCH_ID, TRANSLATE, |_| true), None);
    }

    #[test]
    fn into_any_is_the_call_after_div_that_writes_the_callers_out() {
        let empty_page = vec![
            Step::Lea { address: LOCATION },
            call(0x100),
            Step::LoadRdi,
            call(0x300),
        ];
        let styled = vec![call(0x100), call(0x101), call(0x102)];

        assert_eq!(
            pick_into_any(&[styled.clone(), empty_page.clone()], 0x100),
            Some(0x300)
        );
        assert_eq!(pick_into_any(&[styled], 0x100), None);

        let disagreeing = vec![call(0x100), Step::LoadRdi, call(0x301)];

        assert_eq!(pick_into_any(&[empty_page, disagreeing], 0x100), None);
    }

    #[test]
    fn finds_the_click_handler_slot_from_the_vtable_store() {
        let code = [
            0x48, 0x8d, 0x05, 0x10, 0x00, 0x00, 0x00, 0x48, 0x89, 0x83, 0x48, 0x02, 0x00, 0x00,
        ];

        let instructions: Vec<Instruction> =
            Decoder::with_ip(64, &code, 0x1000, DecoderOptions::NONE)
                .into_iter()
                .collect();

        assert_eq!(
            click_slot_in(&instructions, |vtable| vtable == 0x1017),
            Some(0x240)
        );
        assert_eq!(click_slot_in(&instructions, |_| false), None);
    }

    #[test]
    fn into_element_is_the_conversion_both_paths_of_the_keyed_wrapper_call() {
        let keyed = vec![call(0x400), call(0x500)];
        let wrapper = vec![
            call(0x600),
            call(0x700),
            Step::Call { target: None },
            call(0x700),
        ];

        let inner = |at: usize| {
            if at == 0x500 {
                wrapper.clone()
            } else {
                Vec::new()
            }
        };

        assert_eq!(pick_into_element(&keyed, inner), Some(0x700));
        assert_eq!(pick_into_element(&keyed, |_| vec![call(0x700)]), None);
        assert_eq!(pick_into_element(&[], inner), None);
    }

    #[test]
    fn message_keys_are_stable_and_distinct() {
        assert_eq!(
            message_key("message-logger", "NAME"),
            "VIBECORD_PLUGIN_MESSAGE_LOGGER_NAME"
        );
        assert_ne!(
            message_hash("VIBECORD_PLUGIN_A_NAME"),
            message_hash("VIBECORD_PLUGIN_A_DESCRIPTION")
        );
    }

    fn plugin_with(enabled: bool) -> PluginView {
        let setting = |key: &str, kind: SettingKindView, value: Value| SettingView {
            key: key.into(),
            description: format!("{key} description"),
            kind,
            value,
        };

        PluginView {
            id: "message-logger".into(),
            name: "Message Logger".into(),
            description: "Keeps deleted messages".into(),
            enabled,
            required: false,
            faulted: false,
            settings: vec![
                setting("log_deletes", SettingKindView::Bool, Value::Bool(true)),
                setting(
                    "cache_size",
                    SettingKindView::Integer {
                        min: 1,
                        max: 10,
                        default: 5,
                    },
                    Value::from(5),
                ),
                setting("ignore_bots", SettingKindView::Bool, Value::Bool(false)),
                setting("broken", SettingKindView::Bool, Value::from("yes")),
            ],
        }
    }

    #[test]
    fn a_running_plugin_lists_its_switch_settings_in_order() {
        let plugin = plugin_with(true);

        let rows: Vec<(&str, bool)> = switch_settings(&plugin)
            .map(|(setting, checked)| (setting.key.as_str(), checked))
            .collect();

        assert_eq!(rows, [("log_deletes", true), ("ignore_bots", false)]);
        assert_eq!(switch_settings(&plugin_with(false)).count(), 0);
    }

    #[test]
    fn setting_rows_get_their_own_ids_keys_and_label() {
        let plugin = plugin_with(true);

        let spec = RowSpec::setting(&plugin, &plugin.settings[0]);

        assert_eq!(spec.cache_key, "message-logger/log_deletes");
        assert_eq!(spec.row_id, "vibecord-setting-message-logger-log_deletes");
        assert_eq!(
            spec.name_key,
            "VIBECORD_PLUGIN_MESSAGE_LOGGER_SETTING_LOG_DELETES_NAME"
        );
        assert_eq!(spec.name, "Log deletes");
        assert_eq!(spec.description, "log_deletes description");
        assert_ne!(spec.switch_id, RowSpec::plugin(&plugin).switch_id);
    }

    #[test]
    fn the_heading_functions_follow_the_translate_call() {
        let steps = vec![
            Step::Lea { address: 0x7000 },
            call(0x100),
            call(TRANSLATE),
            call(0x301),
            call(0x302),
            call(0x303),
        ];

        assert_eq!(
            pick_heading(&steps, TRANSLATE),
            Some(Heading {
                make: 0x301,
                append: 0x302,
            })
        );
        assert_eq!(pick_heading(&steps, 0x999), None);
        assert_eq!(pick_heading(&steps[..4], TRANSLATE), None);
    }

    fn decoded(code: &[u8]) -> Vec<Instruction> {
        Decoder::with_ip(64, code, 0x1000, DecoderOptions::NONE)
            .into_iter()
            .collect()
    }

    #[test]
    fn the_search_query_is_the_field_the_callee_copies_and_reads() {
        let code = [
            0x53, 0x48, 0x83, 0xec, 0x40, 0x48, 0x81, 0xc6, 0x88, 0x01, 0x00, 0x00, 0x48, 0x8d,
            0x7c, 0x24, 0x38, 0xe8, 0x00, 0x00, 0x00, 0x00, 0x4c, 0x89, 0xe7, 0x48, 0x8d, 0x7c,
            0x24, 0x38, 0xff, 0x15, 0x00, 0x01, 0x00, 0x00,
        ];

        let found = search_query_in(&decoded(&code), |_| Some(0xaaaa));

        assert_eq!(
            found,
            Some(SearchQuery {
                offset: 0x188,
                as_str: 0xaaaa,
            })
        );
        assert_eq!(
            search_query_in(&decoded(&code[..30]), |_| Some(0xaaaa)),
            None
        );
        assert_eq!(search_query_in(&decoded(&code), |_| None), None);
    }

    fn named(id: &str, name: &str, enabled: bool) -> PluginView {
        PluginView {
            id: id.into(),
            name: name.into(),
            description: format!("{name} does things"),
            enabled,
            required: false,
            faulted: false,
            settings: Vec::new(),
        }
    }

    #[test]
    fn listing_sorts_by_name_and_keeps_each_plugins_own_index() {
        let plugins = vec![
            plugin_with(true),
            named("hide-quests", "Hide Quests", false),
            named("anonymise", "anonymiseFileNames", true),
        ];

        let shown: Vec<(usize, &str)> = listed(&plugins, "")
            .iter()
            .map(|listed| (listed.index, listed.plugin.name.as_str()))
            .collect();

        assert_eq!(
            shown,
            [
                (2, "anonymiseFileNames"),
                (1, "Hide Quests"),
                (0, "Message Logger")
            ]
        );
    }

    #[test]
    fn a_search_matches_names_descriptions_and_settings() {
        let plugins = vec![
            plugin_with(true),
            named("hide-quests", "Hide Quests", false),
        ];

        let by_name = listed(&plugins, "  QUESTS ");
        let by_setting = listed(&plugins, "bots");
        let by_description = listed(&plugins, "deleted");

        assert_eq!(by_name.len(), 1);
        assert_eq!(by_name[0].plugin.id, "hide-quests");
        assert_eq!(by_setting.len(), 1);
        assert_eq!(
            by_setting[0]
                .settings
                .iter()
                .map(|(setting, _)| setting.key.as_str())
                .collect::<Vec<_>>(),
            ["ignore_bots"]
        );
        assert_eq!(by_description[0].settings.len(), 2);
        assert!(listed(&plugins, "nothing like this").is_empty());
    }

    #[test]
    fn the_plugins_heading_counts_or_echoes_the_search() {
        let plugins = vec![
            plugin_with(true),
            named("hide-quests", "Hide Quests", false),
        ];

        assert_eq!(plugins_heading(&plugins, 2, ""), "Plugins · 1 of 2 on");
        assert_eq!(plugins_heading(&plugins, 0, "zz"), "No plugins match “zz”");
        assert_eq!(
            plugins_heading(&plugins, 1, "log "),
            "1 plugin matches “log”"
        );
        assert_eq!(plugins_heading(&plugins, 2, "e"), "2 plugins match “e”");
    }
    #[test]
    fn multi_choice_rows_toggle_values_in_their_list() {
        let options = vec![
            MultiChoiceOption {
                value: "4:WATCH_VIDEO".into(),
                label: "Orbs · Watch video".into(),
            },
            MultiChoiceOption {
                value: "2:PLAY_ON_DESKTOP".into(),
                label: "In-game items · Play on desktop".into(),
            },
        ];

        assert_eq!(multi_choice_selected("all", &options), vec![true, true]);
        assert_eq!(
            multi_choice_selected("4:WATCH_VIDEO", &options),
            vec![true, false]
        );
        assert_eq!(
            multi_choice_selected("4:WATCH", &options),
            vec![true, false]
        );
        assert_eq!(multi_choice_toggled("all", &options, 1), "4:WATCH_VIDEO");
        assert_eq!(
            multi_choice_toggled("4:WATCH_VIDEO", &options, 1),
            "4:WATCH_VIDEO,2:PLAY_ON_DESKTOP"
        );
        assert_eq!(multi_choice_toggled("2:PLAY_ON_DESKTOP", &options, 1), "");
        assert_eq!(
            multi_choice_toggled("4:WATCH", &options, 1),
            "4:WATCH_VIDEO,2:PLAY_ON_DESKTOP"
        );
        assert_eq!(multi_choice_all_toggled("all", &options), "");
        assert_eq!(multi_choice_all_toggled("4:WATCH_VIDEO", &options), "all");
    }
}
