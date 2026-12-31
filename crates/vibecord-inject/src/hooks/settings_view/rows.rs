#[cfg(windows)]
use std::sync::OnceLock;
use std::{
    collections::HashMap,
    ffi::c_void,
    panic::{AssertUnwindSafe, catch_unwind},
};

use serde_json::Value;
use vibecord_control::{
    ChoiceOption, PluginView, SettingKindView, SettingView, UpdateView, setting_label,
};

use super::{
    super::{
        ffi::{Shared, keep, leaked_handler},
        page_model::{
            self, BACK_ARGUMENT, CONFIG_ARGUMENT, DATA_ARGUMENT, NumberRow, PageLink,
            SETTINGS_ARGUMENT, TextRow, UPDATE_ARGUMENT,
        },
        silent_typing_button, text_field, update_watch,
    },
    KIT, TEXTS, links_ready,
    listing::{send_value, set_enabled},
    messages::{description_key, message_hash, message_key, static_id},
    page::{Page, TEXT_FIELD_PADDING},
};

const INJECT_CACHE_KEY: &str = "vibecord/inject";

#[repr(C)]
#[cfg(unix)]
pub(super) struct ToggleVtable {
    drop_in_place: extern "C" fn(*mut usize),
    size: usize,
    align: usize,
    call_once: Toggle,
    call_mut: Toggle,
    call: Toggle,
}

#[cfg(unix)]
type Toggle = extern "C-unwind" fn(*const usize, u8, *mut c_void, *mut c_void);

#[cfg(windows)]
#[repr(C)]
#[derive(Clone, Copy)]
pub(super) struct ToggleVtable {
    drop_in_place: usize,
    size: usize,
    align: usize,
    call_once: usize,
    call_mut: usize,
    call: usize,
}

#[cfg(windows)]
impl ToggleVtable {
    const fn new(drop_in_place: usize, callback: usize) -> Self {
        Self {
            drop_in_place,
            size: size_of::<usize>(),
            align: align_of::<usize>(),
            call_once: callback,
            call_mut: callback,
            call: callback,
        }
    }
}

#[cfg(unix)]
pub(super) static TOGGLE_VTABLE: ToggleVtable = ToggleVtable {
    drop_in_place: keep,
    size: size_of::<usize>(),
    align: align_of::<usize>(),
    call_once: toggle,
    call_mut: toggle,
    call: toggle,
};

#[cfg(unix)]
pub(super) static INJECT_VTABLE: ToggleVtable = ToggleVtable {
    drop_in_place: keep,
    size: size_of::<usize>(),
    align: align_of::<usize>(),
    call_once: flip_inject,
    call_mut: flip_inject,
    call: flip_inject,
};

#[cfg(unix)]
pub(super) static UPDATES_VTABLE: ToggleVtable = ToggleVtable {
    drop_in_place: keep,
    size: size_of::<usize>(),
    align: align_of::<usize>(),
    call_once: flip_updates,
    call_mut: flip_updates,
    call: flip_updates,
};

#[cfg(unix)]
pub(super) static SETTING_VTABLE: ToggleVtable = ToggleVtable {
    drop_in_place: keep,
    size: size_of::<usize>(),
    align: align_of::<usize>(),
    call_once: flip_setting,
    call_mut: flip_setting,
    call: flip_setting,
};

#[cfg(unix)]
pub(super) static VALUE_VTABLE: ToggleVtable = ToggleVtable {
    drop_in_place: keep,
    size: size_of::<usize>(),
    align: align_of::<usize>(),
    call_once: pick_value,
    call_mut: pick_value,
    call: pick_value,
};

#[cfg(windows)]
static VTABLES: OnceLock<[ToggleVtable; 5]> = OnceLock::new();

#[cfg(windows)]
pub(super) fn callback_targets() -> [usize; 6] {
    [
        keep::<usize> as *const () as usize,
        toggle as *const () as usize,
        flip_inject as *const () as usize,
        flip_updates as *const () as usize,
        flip_setting as *const () as usize,
        pick_value as *const () as usize,
    ]
}

#[cfg(windows)]
pub(super) fn install_callback_bridges(targets: [usize; 6]) -> bool {
    VTABLES
        .set([
            ToggleVtable::new(targets[0], targets[1]),
            ToggleVtable::new(targets[0], targets[2]),
            ToggleVtable::new(targets[0], targets[3]),
            ToggleVtable::new(targets[0], targets[4]),
            ToggleVtable::new(targets[0], targets[5]),
        ])
        .is_ok()
        || VTABLES.get().is_some()
}

pub(super) fn toggle_vtable() -> &'static ToggleVtable {
    #[cfg(unix)]
    {
        &TOGGLE_VTABLE
    }
    #[cfg(windows)]
    {
        &VTABLES.get().expect("Settings callback bridges installed")[0]
    }
}

pub(super) fn inject_vtable() -> &'static ToggleVtable {
    #[cfg(unix)]
    {
        &INJECT_VTABLE
    }
    #[cfg(windows)]
    {
        &VTABLES.get().expect("Settings callback bridges installed")[1]
    }
}

pub(super) fn updates_vtable() -> &'static ToggleVtable {
    #[cfg(unix)]
    {
        &UPDATES_VTABLE
    }
    #[cfg(windows)]
    {
        &VTABLES.get().expect("Settings callback bridges installed")[2]
    }
}

pub(super) fn setting_vtable() -> &'static ToggleVtable {
    #[cfg(unix)]
    {
        &SETTING_VTABLE
    }
    #[cfg(windows)]
    {
        &VTABLES.get().expect("Settings callback bridges installed")[3]
    }
}

pub(super) fn value_vtable() -> &'static ToggleVtable {
    #[cfg(unix)]
    {
        &VALUE_VTABLE
    }
    #[cfg(windows)]
    {
        &VTABLES.get().expect("Settings callback bridges installed")[4]
    }
}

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

pub(super) struct RowText {
    pub(super) switch_id: &'static str,
    pub(super) name_key: &'static str,
    pub(super) name: &'static str,
    pub(super) description_key: &'static str,
    pub(super) description: &'static str,
    pub(super) links: &'static [(&'static str, &'static str)],
    pub(super) handler: usize,
}

fn leak(text: String) -> &'static str {
    Box::leak(text.into_boxed_str())
}

struct RowSpec {
    cache_key: String,
    switch_id: String,
    name_key: String,
    name: String,
    description_key: String,
    description: String,
    links: Vec<(&'static str, String)>,
}

impl RowSpec {
    fn plugin(plugin: &PluginView, compact: bool) -> Self {
        let (layout, part, description) = if compact {
            (
                "compact",
                "COMPACT_DESCRIPTION",
                page_model::compact_card(plugin),
            )
        } else {
            (
                "card",
                "CARD_DESCRIPTION",
                page_model::card_description(plugin, links_ready()),
            )
        };

        Self {
            cache_key: format!("{layout}/{}", plugin.id),
            switch_id: format!("vibecord-switch-{}", plugin.id),
            name_key: message_key(&plugin.id, "NAME"),
            name: plugin.name.clone(),
            description_key: description_key(plugin, part, &description),
            description,
            links: vec![(SETTINGS_ARGUMENT, PageLink::Plugin(plugin.id.clone()).url())],
        }
    }

    fn opened(plugin: &PluginView) -> Self {
        let description = page_model::open_description(
            plugin,
            links_ready() && !back_row_available(),
            text_fields_ready(),
        );

        Self {
            cache_key: format!("open/{}", plugin.id),
            switch_id: format!("vibecord-switch-{}", plugin.id),
            name_key: message_key(&plugin.id, "NAME"),
            name: plugin.name.clone(),
            description_key: description_key(plugin, "OPEN_DESCRIPTION", &description),
            description,
            links: vec![(BACK_ARGUMENT, PageLink::Plugins.url())],
        }
    }

    fn inject() -> Self {
        Self {
            cache_key: INJECT_CACHE_KEY.to_owned(),
            switch_id: "vibecord-switch-inject".to_owned(),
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

    fn updates(update: &UpdateView) -> Self {
        let description = page_model::update_description(&update.stage, links_ready());
        let hash = message_hash(&description);

        Self {
            cache_key: format!("vibecord/updates/{hash:016X}"),
            switch_id: "vibecord-switch-updates".to_owned(),
            name_key: "VIBECORD_UPDATES_NAME".to_owned(),
            name: "Automatic updates".to_owned(),
            description_key: format!("VIBECORD_UPDATES_DESCRIPTION_{hash:016X}"),
            description,
            links: vec![(UPDATE_ARGUMENT, PageLink::Update.url())],
        }
    }

    fn setting(plugin: &PluginView, setting: &SettingView) -> Self {
        let part = setting_part(&setting.key);

        Self {
            cache_key: format!("{}/{}", plugin.id, setting.key),
            switch_id: format!("vibecord-switch-{}-{}", plugin.id, setting.key),
            name_key: message_key(&plugin.id, &format!("{part}_NAME")),
            name: setting_label(&setting.key),
            description_key: message_key(&plugin.id, &format!("{part}_DESCRIPTION")),
            description: page_model::rich_escape(&setting.description),
            links: Vec::new(),
        }
    }

    fn option(plugin: &PluginView, setting: &SettingView, option: &ChoiceOption) -> Self {
        let value = &option.value;
        let part = format!("{}_{}", setting_part(&setting.key), setting_part(value));

        Self {
            cache_key: format!("{}/{}/{value}", plugin.id, setting.key),
            switch_id: format!("vibecord-switch-{}-{}-{value}", plugin.id, setting.key),
            name_key: message_key(&plugin.id, &format!("{part}_NAME")),
            name: page_model::option_label(setting, option),
            description_key: message_key(&plugin.id, &format!("{part}_DESCRIPTION")),
            description: page_model::rich_escape(&setting.description),
            links: Vec::new(),
        }
    }

    fn list_option(
        plugin: &PluginView,
        setting: &SettingView,
        option: &ChoiceOption,
        next: &Value,
    ) -> Self {
        let value = &option.value;
        let part = format!("{}_{}", setting_part(&setting.key), setting_part(value));

        Self {
            cache_key: format!(
                "{}/{}/{value}/{:016X}",
                plugin.id,
                setting.key,
                message_hash(&next.to_string())
            ),
            switch_id: format!("vibecord-switch-{}-{}-{value}", plugin.id, setting.key),
            name_key: message_key(&plugin.id, &format!("{part}_NAME")),
            name: page_model::option_label(setting, option),
            description_key: message_key(&plugin.id, &format!("{part}_DESCRIPTION")),
            description: page_model::rich_escape(&setting.description),
            links: Vec::new(),
        }
    }

    fn number(plugin: &PluginView, setting: &SettingView, row: NumberRow) -> Self {
        let value = setting.value.as_i64().unwrap_or_default();
        let part = format!("{}_{}", setting_part(&setting.key), value.unsigned_abs());

        Self {
            cache_key: format!("{}/{}", plugin.id, setting.key),
            switch_id: format!("vibecord-switch-{}-{}", plugin.id, setting.key),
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
            name_key: message_key(&plugin.id, &format!("{part}_NAME")),
            name: row.label,
            description_key: message_key(&plugin.id, &format!("{part}_DESCRIPTION")),
            description: row.description,
            links: Vec::new(),
        }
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

    let handler = leaked_handler(handler_value());

    let text: &'static RowText = Box::leak(Box::new(RowText {
        switch_id: leak(spec.switch_id),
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

pub(super) fn plugin_row(index: usize, plugin: &PluginView) -> &'static RowText {
    row_text(RowSpec::plugin(plugin, false), || index)
}

pub(super) fn plugin_card(index: usize, plugin: &PluginView) -> &'static RowText {
    row_text(RowSpec::plugin(plugin, cfg!(windows)), || index)
}

pub(super) fn opened_row(index: usize, plugin: &PluginView) -> &'static RowText {
    row_text(RowSpec::opened(plugin), || index)
}

pub(super) fn inject_row() -> &'static RowText {
    row_text(RowSpec::inject(), || 0)
}

pub(super) fn updates_row(update: &UpdateView) -> &'static RowText {
    row_text(RowSpec::updates(update), || 0)
}

fn back_row_available() -> bool {
    KIT.get()
        .is_some_and(|kit| kit.heading.is_some() && kit.flex.is_some())
        && silent_typing_button::back_button_available()
}

pub(super) fn setting_row(plugin: &PluginView, setting: &SettingView) -> &'static RowText {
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

extern "C-unwind" fn flip_inject(
    _value: *const usize,
    checked: u8,
    _window: *mut c_void,
    _cx: *mut c_void,
) {
    let _ = catch_unwind(AssertUnwindSafe(|| update_watch::set_inject(checked != 0)));
}

extern "C-unwind" fn flip_updates(
    _value: *const usize,
    checked: u8,
    _window: *mut c_void,
    _cx: *mut c_void,
) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        update_watch::set_automatic(checked != 0)
    }));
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

impl Page {
    pub(super) fn add_setting(&mut self, plugin: &PluginView, setting: &SettingView) {
        match &setting.kind {
            SettingKindView::Bool { .. } => {
                if let Some(checked) = setting.value.as_bool() {
                    self.add_row(checked, setting_row(plugin, setting), setting_vtable());
                }
            }

            SettingKindView::Choice { options, .. } => {
                for option in options {
                    let spec = RowSpec::option(plugin, setting, option);
                    let value = Value::String(option.value.clone());
                    let checked = setting.value == value;

                    let text = value_row(spec, plugin, &setting.key, value, true);

                    self.add_row(checked, text, value_vtable());
                }
            }

            SettingKindView::Integer { default, .. } => {
                let Some(row) = page_model::number_row(setting, links_ready()) else {
                    return;
                };
                let checked = setting.value.as_i64() != Some(*default);

                let spec = RowSpec::number(plugin, setting, row);
                let text = value_row(spec, plugin, &setting.key, Value::from(*default), false);

                self.add_row(checked, text, value_vtable());
            }

            SettingKindView::Text { .. } => self.add_text(plugin, setting),
            SettingKindView::List { options, .. } => self.add_list(plugin, setting, options),
        }
    }

    fn add_list(&mut self, plugin: &PluginView, setting: &SettingView, options: &[ChoiceOption]) {
        for option in options {
            let checked = page_model::list_contains(setting, &option.value);
            let next = page_model::list_toggled(setting, options, &option.value);

            let spec = RowSpec::list_option(plugin, setting, option, &next);
            let text = value_row(spec, plugin, &setting.key, next, !checked);

            self.add_row(checked, text, value_vtable());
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

        self.add_row(checked, text, value_vtable());

        if let Some(id) = static_id(format!("vibecord-text-{}-{}", plugin.id, setting.key)) {
            self.add_field(fields, id, &handle, TEXT_FIELD_PADDING);
        }
    }
}

#[cfg(test)]
mod tests {
    use vibecord_control::UpdateStage;

    use super::{super::super::page_model::fixtures::plugin_with, *};

    #[test]
    fn the_updates_row_takes_new_keys_with_new_words() {
        let spec = |stage| {
            RowSpec::updates(&UpdateView {
                automatic: true,
                stage,
            })
        };

        let current = spec(UpdateStage::Current);
        let again = spec(UpdateStage::Current);
        let checking = spec(UpdateStage::Checking);

        assert_eq!(current.cache_key, again.cache_key);
        assert_eq!(current.description_key, again.description_key);
        assert_ne!(current.cache_key, checking.cache_key);
        assert_ne!(current.description_key, checking.description_key);
        assert_eq!(current.name_key, checking.name_key);
    }

    #[test]
    fn setting_rows_get_their_own_ids_keys_and_label() {
        let plugin = plugin_with(true);

        let spec = RowSpec::setting(&plugin, &plugin.settings[0]);

        assert_eq!(spec.cache_key, "message-logger/log_deletes");
        assert_eq!(
            spec.name_key,
            "VIBECORD_PLUGIN_MESSAGE_LOGGER_SETTING_LOG_DELETES_NAME"
        );
        assert_eq!(spec.name, "Log deletes");
        assert_eq!(spec.description, "log_deletes description");
        assert_ne!(spec.switch_id, RowSpec::plugin(&plugin, false).switch_id);
    }

    #[test]
    fn compact_cards_and_search_results_share_the_switch_but_cache_separate_text() {
        let plugin = plugin_with(true);

        let row = RowSpec::plugin(&plugin, false);
        let card = RowSpec::plugin(&plugin, true);

        assert_eq!(card.switch_id, row.switch_id);
        assert_eq!(card.links, row.links);
        assert_eq!(card.description, page_model::compact_card(&plugin));
        assert_ne!(card.cache_key, row.cache_key);
        assert_ne!(card.description_key, row.description_key);
    }
}
