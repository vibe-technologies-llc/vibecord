use std::{
    collections::HashMap,
    ffi::c_void,
    panic::{AssertUnwindSafe, catch_unwind},
    sync::OnceLock,
    time::{Duration, Instant},
};

use iced_x86::{Decoder, DecoderOptions, Instruction, Mnemonic, OpKind, Register};
use parking_lot::Mutex;
use serde_json::Value;
use tracing::warn;
use vibecord_control::{
    Client, PluginView, Request, Response, SettingKindView, SettingView, setting_label,
};

use crate::image::MainImage;

const SWITCH_ANCHOR: &[u8] = b"set-devmode";
const ROW_ANCHOR: &[u8] = b"developer_mode";
const ARM_DECODE_BYTES: usize = 0x400;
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
pub struct ViewKit {
    pub picks: ArmPicks,
    pub translate: usize,
    pub into_any: usize,
    pub click_slot: usize,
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
static PROVIDER_DATA: u8 = 1;

pub fn install_kit(kit: ViewKit) {
    let _ = KIT.set(kit);
}

pub fn provider() -> Option<(usize, usize)> {
    KIT.get()?;

    Some((
        &PROVIDER_DATA as *const u8 as usize,
        build as *const () as usize,
    ))
}

#[repr(C)]
struct MessageDefault {
    text: *const u8,
    len: usize,
    tag: u64,
    reserved: u64,
}

const STATIC_TEXT_TAG: u64 = 1;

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

static SETTING_VTABLE: ToggleVtable = ToggleVtable {
    drop_in_place: keep,
    size: size_of::<usize>(),
    align: align_of::<usize>(),
    call_once: flip_setting,
    call_mut: flip_setting,
    call: flip_setting,
};

struct SettingTarget {
    plugin: String,
    key: String,
}

struct RowText {
    switch_id: &'static str,
    row_id: &'static str,
    name_key: &'static str,
    name: &'static str,
    description_key: &'static str,
    description: &'static str,
    handler: usize,
}

fn leak(text: String) -> &'static str {
    Box::leak(text.into_boxed_str())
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
}

impl RowSpec {
    fn plugin(plugin: &PluginView) -> Self {
        Self {
            cache_key: plugin.id.clone(),
            switch_id: format!("vibecord-switch-{}", plugin.id),
            row_id: format!("vibecord-plugin-{}", plugin.id),
            name_key: message_key(&plugin.id, "NAME"),
            name: plugin.name.clone(),
            description_key: message_key(&plugin.id, "DESCRIPTION"),
            description: plugin.description.clone(),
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
            description: setting.description.clone(),
        }
    }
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
        handler: handler as *mut Shared<usize> as usize,
    }));

    texts.insert(spec.cache_key, text);

    text
}

fn plugin_row(index: usize, plugin: &PluginView) -> &'static RowText {
    row_text(RowSpec::plugin(plugin), || index)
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

pub fn switch_settings(plugin: &PluginView) -> impl Iterator<Item = (&SettingView, bool)> {
    plugin
        .settings
        .iter()
        .filter(|_| plugin.enabled)
        .filter(|setting| setting.kind == SettingKindView::Bool)
        .filter_map(|setting| Some((setting, setting.value.as_bool()?)))
}

fn fetch_plugins() -> Option<Vec<PluginView>> {
    let mut client = Client::from_env(CONTROL_TIMEOUT)
        .inspect_err(|error| warn!(%error, "the vibecord page could not reach the control socket"))
        .ok()?;

    client
        .plugins()
        .inspect_err(|error| warn!(%error, "listing plugins for the vibecord page failed"))
        .ok()
}

struct Listing {
    plugins: Vec<PluginView>,
    fetched: Instant,
}

fn plugins() -> Vec<PluginView> {
    let mut cached = PLUGINS.lock();

    let stale = cached
        .as_ref()
        .is_none_or(|listing| listing.fetched.elapsed() >= PLUGINS_FRESH_FOR);

    if stale && let Some(plugins) = fetch_plugins() {
        *cached = Some(Listing {
            plugins,
            fetched: Instant::now(),
        });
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
    if let Some(slot) = PLUGINS.lock().as_mut().and_then(|listing| {
        listing
            .plugins
            .iter_mut()
            .find(|plugin| plugin.id == view.id)
    }) {
        *slot = view;
    }
}

fn set_setting(target: &SettingTarget, checked: bool) {
    let answer = Client::from_env(CONTROL_TIMEOUT).and_then(|mut client| {
        client.send(&Request::SetValue {
            plugin: target.plugin.clone(),
            key: target.key.clone(),
            value: Value::Bool(checked),
        })
    });

    match answer {
        Ok(Response::Changed { plugin, .. }) => replace_plugin(plugin),
        Ok(other) => warn!(
            plugin = target.plugin,
            key = target.key,
            answer = other.name(),
            "the control socket refused a setting change"
        ),
        Err(error) => warn!(
            plugin = target.plugin,
            key = target.key,
            %error,
            "changing a setting from the vibecord page failed"
        ),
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
type Combine = extern "C-unwind" fn(*mut u8, *mut u8, *mut u8) -> *mut u8;
type Keyed = extern "C-unwind" fn(*mut u8, *const u8, usize, *mut u8, *mut c_void) -> *mut u8;

fn static_default(text: &'static str) -> MessageDefault {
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
    fn new(kit: ViewKit, app: *mut c_void) -> Self {
        Self {
            kit,
            app,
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

    fn translate_rich(&mut self, key: &'static str, text: &'static str) {
        function::<RichTranslate>(self.kit.picks.rich_translate)(
            self.text.at(),
            key.as_ptr(),
            key.len(),
            message_hash(key),
            &static_default(text),
            std::ptr::NonNull::<MessageArgument>::dangling().as_ptr(),
            0,
        );
    }

    fn open_column(&mut self) {
        let picks = self.kit.picks;

        function::<Make>(picks.div)(self.next.at(), picks.location as *const c_void);
        function::<Restyle>(picks.column[0])(self.column.at(), self.next.at());
        function::<Restyle>(picks.column[1])(self.next.at(), self.column.at());
        std::mem::swap(&mut self.column, &mut self.next);
    }

    fn add_row(&mut self, checked: bool, text: &'static RowText, vtable: &'static ToggleVtable) {
        let picks = self.kit.picks;

        function::<NewSwitch>(picks.switch)(
            self.switch.at(),
            text.switch_id.as_ptr(),
            text.switch_id.len(),
            checked,
        );

        self.translate(text.name_key, text.name);
        function::<Combine>(picks.label)(self.labelled.at(), self.switch.at(), self.text.at());

        self.translate_rich(text.description_key, text.description);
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

        function::<Restyle>(picks.row_element)(self.element.at(), self.described.at());
        function::<Keyed>(picks.keyed)(
            self.keyed.at(),
            text.row_id.as_ptr(),
            text.row_id.len(),
            self.element.at(),
            self.app,
        );
        function::<Combine>(picks.child)(self.next.at(), self.column.at(), self.keyed.at());
        std::mem::swap(&mut self.column, &mut self.next);
    }

    fn finish(mut self, out: *mut u8) {
        function::<Restyle>(self.kit.into_any)(out, self.column.at());
    }
}

extern "C-unwind" fn build() -> usize {
    draw as *const () as usize
}

extern "C-unwind" fn draw(out: *mut u8, _view: *mut c_void, _window: *mut c_void, cx: *mut c_void) {
    let Some(kit) = KIT.get().copied() else {
        return;
    };

    let app = unsafe { *cx.cast::<*mut c_void>() };
    let plugins = catch_unwind(plugins).unwrap_or_default();

    let mut page = Page::new(kit, app);

    page.open_column();

    for (index, plugin) in plugins.iter().enumerate() {
        page.add_row(plugin.enabled, plugin_row(index, plugin), &TOGGLE_VTABLE);

        for (setting, checked) in switch_settings(plugin) {
            page.add_row(checked, setting_row(plugin, setting), &SETTING_VTABLE);
        }
    }

    page.finish(out);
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
            name: "MessageLogger".into(),
            description: "Keeps deleted messages".into(),
            enabled,
            faulted: false,
            settings: vec![
                setting("log_deletes", SettingKindView::Bool, Value::Bool(true)),
                setting(
                    "cache_size",
                    SettingKindView::Integer { min: 1, max: 10 },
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
}
