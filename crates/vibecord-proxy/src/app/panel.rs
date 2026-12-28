use std::borrow::Cow;

use serde_json::{Value, json};
use vibecord_control::setting_label;
use vibecord_plugin_api::{
    Editor, PluginSettings, SettingKind, SettingSpec, SettingValue, Snowflake,
};

use crate::{FaultState, PluginState};

const PREFIX: &str = "vibecord";
const MAX_ROWS: usize = 5;
const BUTTONS_PER_ROW: usize = 5;
const MAX_MODAL_INPUTS: usize = 5;
const MAX_EDIT_PAGES: usize = 3;
const MAX_SELECT_OPTIONS: usize = 25;
const PLUGINS_PER_PAGE: usize = MAX_SELECT_OPTIONS;
const LABEL_LIMIT: usize = 80;
const MODAL_LABEL_LIMIT: usize = 45;
const PLACEHOLDER_LIMIT: usize = 100;
const SUMMARY_LIMIT: usize = 90;
const OVERVIEW_LINE_LIMIT: usize = 130;
const OVERVIEW_NOTICE_LIMIT: usize = 400;
const PARAGRAPH_THRESHOLD: usize = 60;

const ACTION_ROW: u64 = 1;
const BUTTON: u64 = 2;
const STRING_SELECT: u64 = 3;
const TEXT_INPUT: u64 = 4;
const PRIMARY: u64 = 1;
const SECONDARY: u64 = 2;
const SUCCESS: u64 = 3;
const DANGER: u64 = 4;
const SHORT: u64 = 1;
const PARAGRAPH: u64 = 2;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    Page {
        page: usize,
    },
    Open {
        plugin: String,
    },
    SetEnabled {
        plugin: String,
        enabled: bool,
    },
    Flip {
        plugin: String,
        key: String,
    },
    Choose {
        plugin: String,
        key: String,
        value: String,
    },
    Pick {
        plugin: String,
        key: String,
        values: Vec<String>,
    },
    Edit {
        plugin: String,
        page: usize,
    },
    Save {
        plugin: String,
        panel: Snowflake,
    },
}

impl Action {
    pub fn parse(custom_id: &str, values: &[String]) -> Option<Self> {
        let mut parts = custom_id.split(':');

        if parts.next()? != PREFIX {
            return None;
        }

        let verb = parts.next()?;
        let mut owned = || parts.next().map(str::to_owned);

        match verb {
            "home" => Some(Self::Page { page: 0 }),
            "page" => Some(Self::Page {
                page: owned()?.parse().ok()?,
            }),
            "open" => Some(Self::Open {
                plugin: values.first()?.clone(),
            }),
            "enable" => Some(Self::SetEnabled {
                plugin: owned()?,
                enabled: owned()? == "on",
            }),
            "flip" => Some(Self::Flip {
                plugin: owned()?,
                key: owned()?,
            }),
            "choose" => Some(Self::Choose {
                plugin: owned()?,
                key: owned()?,
                value: values.first()?.clone(),
            }),
            "pick" => Some(Self::Pick {
                plugin: owned()?,
                key: owned()?,
                values: values.to_vec(),
            }),
            "edit" => Some(Self::Edit {
                plugin: owned()?,
                page: owned().and_then(|page| page.parse().ok()).unwrap_or(0),
            }),
            "save" => Some(Self::Save {
                plugin: owned()?,
                panel: owned()?.parse().ok()?,
            }),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Panel {
    pub content: String,
    pub components: Vec<Value>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Modal {
    pub custom_id: String,
    pub title: String,
    pub components: Vec<Value>,
}

pub fn overview(plugins: &[PluginState], page: usize, notice: Option<&str>) -> Panel {
    let pages = page_count(plugins);
    let page = page.min(pages - 1);
    let shown = page_slice(plugins, page);

    let mut lines = vec![
        "## vibecord".to_owned(),
        "-# Pick a plugin to turn it on or off and change its settings. Changes apply at once and are saved to your config.".to_owned(),
        format!("**Page {} of {pages}, {} plugins**", page + 1, plugins.len()),
    ];

    lines.extend(shown.iter().map(overview_line));

    push_notice(
        &mut lines,
        notice
            .map(|notice| clip(notice, OVERVIEW_NOTICE_LIMIT))
            .as_deref(),
    );

    let mut rows = vec![picker(shown, None)];

    if pages > 1 {
        rows.push(page_buttons(page, pages));
    }

    Panel {
        content: lines.join("\n"),
        components: rows,
    }
}

fn overview_line(state: &PluginState) -> String {
    let line = format!(
        "{} **{}** — {}",
        status_mark(state),
        state.meta.name,
        clip(state.meta.description, SUMMARY_LIMIT)
    );

    clip(&line, OVERVIEW_LINE_LIMIT)
}

fn page_count(plugins: &[PluginState]) -> usize {
    plugins.len().div_ceil(PLUGINS_PER_PAGE).max(1)
}

fn page_slice(plugins: &[PluginState], page: usize) -> &[PluginState] {
    plugins
        .chunks(PLUGINS_PER_PAGE)
        .nth(page)
        .unwrap_or_default()
}

fn page_of(plugins: &[PluginState], id: &str) -> usize {
    plugins
        .iter()
        .position(|state| state.meta.id == id)
        .map_or(0, |position| position / PLUGINS_PER_PAGE)
}

fn page_buttons(page: usize, pages: usize) -> Value {
    let last = pages - 1;
    let to = |target: usize, label: &str| {
        let mut entry = button(format!("{PREFIX}:page:{target}"), label, SECONDARY);

        entry["disabled"] = json!(target == page);
        entry
    };

    row(vec![
        to(page.saturating_sub(1), "Previous"),
        to(last.min(page + 1), "Next"),
    ])
}

pub fn plugin(state: &PluginState, plugins: &[PluginState], notice: Option<&str>) -> Panel {
    let meta = state.meta;
    let mut lines = vec![
        format!("## {} {}", status_mark(state), meta.name),
        meta.description.to_owned(),
        format!("**Status:** {}", status_word(state)),
    ];

    if visible(state).next().is_some() {
        lines.push("**Settings**".to_owned());
        lines.extend(visible(state).map(|spec| setting_line(spec, &state.settings)));
    }

    let page = page_of(plugins, meta.id);
    let mut rows = vec![
        picker(page_slice(plugins, page), Some(meta.id)),
        actions(state, page),
    ];
    let mut dropped = false;

    let toggles: Vec<Value> = visible(state)
        .filter_map(|spec| toggle(meta.id, spec, &state.settings))
        .collect();

    for chunk in toggles.chunks(BUTTONS_PER_ROW) {
        if rows.len() < MAX_ROWS {
            rows.push(row(chunk.to_vec()));
        } else {
            dropped = true;
        }
    }

    for select in visible(state).filter_map(|spec| choice(meta.id, spec, &state.settings)) {
        if rows.len() < MAX_ROWS {
            rows.push(row(vec![select]));
        } else {
            dropped = true;
        }
    }

    if edit_pages(state) * MAX_MODAL_INPUTS < typed_count(state) {
        dropped = true;
    }

    if dropped {
        lines
            .push("-# Some settings do not fit on this panel; set them in config.toml.".to_owned());
    }

    push_notice(&mut lines, notice);

    Panel {
        content: lines.join("\n"),
        components: rows,
    }
}

pub fn editor(state: &PluginState, panel: Snowflake, page: usize) -> Option<Modal> {
    let meta = state.meta;
    let pages = edit_pages(state);

    if page >= pages {
        return None;
    }

    let inputs: Vec<Value> = visible(state)
        .filter(|spec| is_typed_in(spec))
        .skip(page * MAX_MODAL_INPUTS)
        .take(MAX_MODAL_INPUTS)
        .map(|spec| {
            let current = match state.settings.get(spec.key) {
                Some(SettingValue::Integer(value)) => value.to_string(),
                Some(SettingValue::Text(value)) => value.clone(),
                _ => String::new(),
            };
            let label = match spec.kind {
                SettingKind::Integer { min, max, .. } => {
                    format!("{} ({min}–{max})", setting_label(spec.key))
                }

                _ => setting_label(spec.key),
            };
            let style = if current.chars().count() > PARAGRAPH_THRESHOLD {
                PARAGRAPH
            } else {
                SHORT
            };

            row(vec![json!({
                "type": TEXT_INPUT,
                "custom_id": spec.key,
                "label": clip(&label, MODAL_LABEL_LIMIT),
                "style": style,
                "value": current,
                "placeholder": clip(spec.description, PLACEHOLDER_LIMIT),
                "required": false,
            })])
        })
        .collect();

    (!inputs.is_empty()).then(|| Modal {
        custom_id: format!("{PREFIX}:save:{}:{panel}", meta.id),
        title: clip(
            &if pages > 1 {
                format!("{} settings {}/{pages}", meta.name, page + 1)
            } else {
                format!("{} settings", meta.name)
            },
            MODAL_LABEL_LIMIT,
        ),
        components: inputs,
    })
}

pub fn typed_value(spec: &SettingSpec, raw: &str) -> Value {
    match spec.kind {
        SettingKind::Integer { .. } => raw
            .trim()
            .parse::<i64>()
            .map_or_else(|_| Value::String(raw.to_owned()), Value::from),
        _ => Value::String(raw.to_owned()),
    }
}

fn visible(state: &PluginState) -> impl Iterator<Item = &'static SettingSpec> {
    state
        .meta
        .settings
        .iter()
        .filter(|spec| state.settings.shown(spec.key))
}

fn typed_count(state: &PluginState) -> usize {
    visible(state).filter(|spec| is_typed_in(spec)).count()
}

fn edit_pages(state: &PluginState) -> usize {
    typed_count(state)
        .div_ceil(MAX_MODAL_INPUTS)
        .min(MAX_EDIT_PAGES)
}

fn is_typed_in(spec: &SettingSpec) -> bool {
    spec.kind.editor() == Editor::Typed
}

fn option_label(spec: &SettingSpec, value: &str) -> String {
    spec.kind
        .options()
        .iter()
        .find(|(option, _)| *option == value)
        .map_or_else(|| value.to_owned(), |(_, label)| (*label).to_owned())
}

fn status_mark(state: &PluginState) -> &'static str {
    match (state.faulted, state.enabled) {
        (true, _) => "🔴",
        (false, true) => "🟢",
        (false, false) => "⚫",
    }
}

fn status_word(state: &PluginState) -> Cow<'static, str> {
    if let Some(fault) = &state.fault {
        return Cow::Owned(crash_line(fault));
    }

    Cow::Borrowed(match state.enabled {
        true if state.meta.required => "always on",
        true => "on",
        false => "off",
    })
}

fn crash_line(fault: &FaultState) -> String {
    let message = fault
        .message
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .replace('`', "ˋ");
    let mut line = format!("stopped after a crash in {}", fault.hook);

    if !message.is_empty() {
        line.push_str(&format!(": `{message}`"));
    }

    if !fault.can_restart {
        line.push_str("; it stays off until Discord restarts");
    }

    line
}

fn setting_line(spec: &SettingSpec, settings: &PluginSettings) -> String {
    let value = match settings.get(spec.key) {
        Some(SettingValue::Bool(true)) => "**on**".to_owned(),
        Some(SettingValue::Bool(false)) => "**off**".to_owned(),
        Some(SettingValue::Integer(value)) => format!("**{value}**"),

        Some(SettingValue::Text(value)) if matches!(spec.kind, SettingKind::Choice { .. }) => {
            format!("**{}**", option_label(spec, value))
        }

        Some(SettingValue::Text(value)) if value.is_empty() => "*(empty)*".to_owned(),
        Some(SettingValue::Text(value)) => format!("`{}`", value.replace('`', "ˋ")),
        Some(SettingValue::List(items)) if items.is_empty() => "*(none)*".to_owned(),
        Some(SettingValue::List(items)) => items
            .iter()
            .map(|item| option_label(spec, item))
            .collect::<Vec<_>>()
            .join(", "),
        None => "*(unset)*".to_owned(),
    };

    format!(
        "- {}: {value} — {}",
        setting_label(spec.key),
        spec.description
    )
}

fn picker(plugins: &[PluginState], selected: Option<&str>) -> Value {
    let options: Vec<Value> = plugins
        .iter()
        .map(|state| {
            json!({
                "label": clip(state.meta.name, LABEL_LIMIT),
                "value": state.meta.id,
                "description": clip(&format!("{} · {}", status_word_short(state), state.meta.description), PLACEHOLDER_LIMIT),
                "default": selected == Some(state.meta.id),
            })
        })
        .collect();

    row(vec![json!({
        "type": STRING_SELECT,
        "custom_id": format!("{PREFIX}:open"),
        "placeholder": "Choose a plugin",
        "options": options,
        "min_values": 1,
        "max_values": 1,
    })])
}

fn status_word_short(state: &PluginState) -> &'static str {
    match (state.faulted, state.enabled) {
        (true, _) => "Crashed",
        (false, true) => "On",
        (false, false) => "Off",
    }
}

fn actions(state: &PluginState, page: usize) -> Value {
    let id = state.meta.id;
    let mut buttons = Vec::new();

    let start = match &state.fault {
        Some(fault) => fault.can_restart.then_some("Start again"),
        None => (!state.enabled).then_some("Turn on"),
    };

    if let Some(label) = start {
        buttons.push(button(format!("{PREFIX}:enable:{id}:on"), label, SUCCESS));
    }

    let turn_off = (state.enabled && !state.meta.required)
        .then(|| button(format!("{PREFIX}:enable:{id}:off"), "Turn off", DANGER));
    let pages = edit_pages(state);
    let others = buttons.len() + pages + 1;

    if others < BUTTONS_PER_ROW {
        buttons.extend(turn_off);
    }

    match pages {
        0 => {}
        1 => buttons.push(button(
            format!("{PREFIX}:edit:{id}"),
            "Edit values",
            PRIMARY,
        )),
        pages => buttons.extend((0..pages).map(|page| {
            button(
                format!("{PREFIX}:edit:{id}:{page}"),
                &format!("Edit values {}", page + 1),
                PRIMARY,
            )
        })),
    }

    buttons.push(button(
        format!("{PREFIX}:page:{page}"),
        "All plugins",
        SECONDARY,
    ));

    row(buttons)
}

fn toggle(plugin: &str, spec: &SettingSpec, settings: &PluginSettings) -> Option<Value> {
    let SettingKind::Bool { .. } = spec.kind else {
        return None;
    };

    let on = settings.get(spec.key) == Some(&SettingValue::Bool(true));
    let label = format!(
        "{}: {}",
        setting_label(spec.key),
        if on { "on" } else { "off" }
    );

    Some(button(
        format!("{PREFIX}:flip:{plugin}:{}", spec.key),
        &label,
        if on { SUCCESS } else { SECONDARY },
    ))
}

fn choice(plugin: &str, spec: &SettingSpec, settings: &PluginSettings) -> Option<Value> {
    let (verb, chosen, max_values): (&str, Vec<&str>, usize) =
        match (spec.kind, settings.get(spec.key)) {
            (SettingKind::Choice { .. }, Some(SettingValue::Text(value))) => {
                ("choose", vec![value.as_str()], 1)
            }

            (SettingKind::List { options, .. }, Some(SettingValue::List(items))) => (
                "pick",
                items.iter().map(String::as_str).collect(),
                options.len().min(MAX_SELECT_OPTIONS),
            ),
            _ => return None,
        };

    Some(json!({
        "type": STRING_SELECT,
        "custom_id": format!("{PREFIX}:{verb}:{plugin}:{}", spec.key),
        "placeholder": clip(&setting_label(spec.key), PLACEHOLDER_LIMIT),
        "options": spec.kind.options().iter().take(MAX_SELECT_OPTIONS).map(|(value, label)| json!({
            "label": clip(&format!("{}: {label}", setting_label(spec.key)), LABEL_LIMIT),
            "value": value,
            "default": chosen.contains(value),
        })).collect::<Vec<_>>(),
        "min_values": if verb == "pick" { 0 } else { 1 },
        "max_values": max_values,
    }))
}

fn button(custom_id: String, label: &str, style: u64) -> Value {
    json!({
        "type": BUTTON,
        "custom_id": custom_id,
        "label": clip(label, LABEL_LIMIT),
        "style": style,
    })
}

fn row(components: Vec<Value>) -> Value {
    json!({ "type": ACTION_ROW, "components": components })
}

fn push_notice(lines: &mut Vec<String>, notice: Option<&str>) {
    if let Some(notice) = notice {
        lines.push(format!("> {notice}"));
    }
}

pub fn clip(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        return text.to_owned();
    }

    let mut clipped: String = text.chars().take(limit.saturating_sub(1)).collect();

    clipped.push('…');
    clipped
}

#[cfg(test)]
mod tests {
    use vibecord_plugin_api::PluginMeta;

    use super::*;

    static META: PluginMeta = PluginMeta {
        id: "sample",
        name: "Sample",
        description: "Does sample things.",
        authors: &[],
        enabled_by_default: true,
        required: false,
        message_commands: &[],
        chat_commands: &[],
        settings: &[
            SettingSpec::bool("log_edits", "Log edits.", true),
            SettingSpec::integer("cache_size", "Cache size.", 10, 1, 100),
            SettingSpec::choice(
                "style",
                "Style.",
                "red",
                &[("red", "Red"), ("plain", "Plain")],
            ),
            SettingSpec::list(
                "kinds",
                "Kinds.",
                &["b"],
                &[("a", "Kind A"), ("b", "Kind B"), ("c", "Kind C")],
            ),
            SettingSpec::integer("edit_limit", "Edit limit.", 5, 1, 9)
                .requires(&[vibecord_plugin_api::Condition::On("log_edits")]),
        ],
    };

    fn crashed(can_restart: bool) -> PluginState {
        PluginState {
            faulted: true,
            fault: Some(FaultState {
                hook: "on_dispatch",
                message: "bad\n`input`".to_owned(),
                can_restart,
            }),
            ..state(true)
        }
    }

    #[test]
    fn a_crash_is_named_and_offers_a_start_again_only_once() {
        let first = plugin(&crashed(true), &[crashed(true)], None);
        let second = plugin(&crashed(false), &[crashed(false)], None);

        assert!(
            first
                .content
                .contains("**Status:** stopped after a crash in on_dispatch: `bad ˋinputˋ`\n")
        );
        assert!(first.components[1].to_string().contains("Start again"));
        assert!(
            second
                .content
                .contains("it stays off until Discord restarts")
        );
        assert!(!second.components[1].to_string().contains("Start again"));
        assert!(second.components[1].to_string().contains("Turn off"));
    }

    fn state(enabled: bool) -> PluginState {
        PluginState {
            meta: &META,
            enabled,
            faulted: false,
            fault: None,
            settings: PluginSettings::defaults(META.settings),
        }
    }

    const fn text(key: &'static str) -> SettingSpec {
        SettingSpec::text(key, "Text.", "")
    }

    static WORDY: PluginMeta = PluginMeta {
        id: "wordy",
        name: "Wordy",
        description: "Has many words.",
        authors: &[],
        enabled_by_default: true,
        required: false,
        message_commands: &[],
        chat_commands: &[],
        settings: &[
            text("a"),
            text("b"),
            text("c"),
            text("d"),
            text("e"),
            text("f"),
            text("g"),
        ],
    };

    fn custom_ids(panel: &Panel) -> Vec<String> {
        panel
            .components
            .iter()
            .flat_map(|row| row["components"].as_array().cloned().unwrap_or_default())
            .map(|component| {
                component["custom_id"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned()
            })
            .collect()
    }

    #[test]
    fn a_list_is_a_multi_select_with_its_entries_chosen() {
        let panel = plugin(&state(true), &[state(true)], None);

        let select = panel
            .components
            .iter()
            .flat_map(|row| row["components"].as_array().cloned().unwrap_or_default())
            .find(|component| component["custom_id"] == "vibecord:pick:sample:kinds")
            .unwrap();
        let chosen: Vec<&str> = select["options"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|option| option["default"] == true)
            .filter_map(|option| option["value"].as_str())
            .collect();

        assert_eq!(select["min_values"], 0);
        assert_eq!(select["max_values"], 3);
        assert_eq!(chosen, ["b"]);
        assert!(panel.content.contains("Kind B"));
        assert_eq!(
            Action::parse("vibecord:pick:sample:kinds", &["a".into(), "c".into()]),
            Some(Action::Pick {
                plugin: "sample".into(),
                key: "kinds".into(),
                values: vec!["a".into(), "c".into()],
            })
        );
    }

    #[test]
    fn a_setting_whose_condition_fails_is_left_out() {
        let mut off = state(true);

        off.settings.update("log_edits", &json!(false)).unwrap();

        let shown = plugin(&state(true), &[state(true)], None);
        let hidden = plugin(&off, &[off.clone()], None);

        assert!(shown.content.contains("Edit limit"));
        assert!(!hidden.content.contains("Edit limit"));
        assert!(editor(&off, Snowflake(1), 0).is_some_and(|modal| {
            !modal
                .components
                .iter()
                .any(|row| row.to_string().contains("edit_limit"))
        }));
    }

    #[test]
    fn custom_ids_round_trip_into_actions() {
        assert_eq!(
            Action::parse("vibecord:home", &[]),
            Some(Action::Page { page: 0 })
        );
        assert_eq!(
            Action::parse("vibecord:page:3", &[]),
            Some(Action::Page { page: 3 })
        );
        assert_eq!(Action::parse("vibecord:page:next", &[]), None);
        assert_eq!(
            Action::parse("vibecord:open", &["sample".into()]),
            Some(Action::Open {
                plugin: "sample".into()
            })
        );
        assert_eq!(
            Action::parse("vibecord:enable:sample:off", &[]),
            Some(Action::SetEnabled {
                plugin: "sample".into(),
                enabled: false
            })
        );
        assert_eq!(
            Action::parse("vibecord:choose:sample:style", &["plain".into()]),
            Some(Action::Choose {
                plugin: "sample".into(),
                key: "style".into(),
                value: "plain".into()
            })
        );
        assert_eq!(
            Action::parse("vibecord:save:sample:42", &[]),
            Some(Action::Save {
                plugin: "sample".into(),
                panel: Snowflake(42)
            })
        );
        assert_eq!(Action::parse("other:home", &[]), None);
        assert_eq!(Action::parse("vibecord:open", &[]), None);
    }

    #[test]
    fn plugin_panel_offers_every_kind_of_control() {
        let states = [state(true)];

        let panel = plugin(&states[0], &states, Some("saved"));

        assert_eq!(
            custom_ids(&panel),
            vec![
                "vibecord:open",
                "vibecord:enable:sample:off",
                "vibecord:edit:sample",
                "vibecord:page:0",
                "vibecord:flip:sample:log_edits",
                "vibecord:choose:sample:style",
                "vibecord:pick:sample:kinds",
            ]
        );
        assert!(panel.content.contains("## 🟢 Sample"));
        assert!(panel.content.contains("- Cache size: **10** — Cache size."));
        assert!(panel.content.ends_with("> saved"));
        assert_eq!(
            panel.components[0]["components"][0]["options"][0]["default"],
            json!(true)
        );
    }

    #[test]
    fn a_required_plugin_has_no_off_button() {
        static REQUIRED: PluginMeta = PluginMeta {
            required: true,
            ..META
        };

        let states = [PluginState {
            meta: &REQUIRED,
            ..state(true)
        }];

        let panel = plugin(&states[0], &states, None);

        assert!(!custom_ids(&panel).contains(&"vibecord:enable:sample:off".to_owned()));
        assert!(panel.content.contains("always on"));
    }

    #[test]
    fn overview_lists_plugins_with_their_state() {
        let panel = overview(&[state(false)], 0, None);

        assert!(
            panel
                .content
                .contains("⚫ **Sample** — Does sample things.")
        );
        assert_eq!(custom_ids(&panel), vec!["vibecord:open"]);
    }

    static LONG: PluginMeta = PluginMeta {
        name: "A plugin whose name alone runs on for far longer than any built-in name ever would",
        description: "A description that goes on, and on, and on, well past the point where the overview cuts it, so that every line is as long as a line can get.",
        ..META
    };

    fn disabled_buttons(panel: &Panel) -> Vec<(String, bool)> {
        panel.components[1]["components"]
            .as_array()
            .unwrap()
            .iter()
            .map(|button| {
                (
                    button["custom_id"].as_str().unwrap().to_owned(),
                    button["disabled"] == true,
                )
            })
            .collect()
    }

    #[test]
    fn a_hundred_plugins_are_listed_in_pages_that_fit() {
        let states = vec![
            PluginState {
                meta: &LONG,
                ..state(true)
            };
            100
        ];
        let notice = "n".repeat(2000);

        let first = overview(&states, 0, Some(&notice));
        let second = overview(&states, 1, None);
        let last = overview(&states, 3, Some(&notice));
        let beyond = overview(&states, usize::MAX, Some(&notice));

        assert!(
            [&first, &second, &last]
                .iter()
                .all(|panel| panel.content.chars().count() <= 4000)
        );
        assert!(second.content.contains("Page 2 of 4, 100 plugins"));
        assert_eq!(second.content.matches("🟢").count(), 25);
        assert_eq!(
            second.components[0]["components"][0]["options"]
                .as_array()
                .unwrap()
                .len(),
            25
        );
        assert_eq!(
            disabled_buttons(&first),
            [
                ("vibecord:page:0".to_owned(), true),
                ("vibecord:page:1".to_owned(), false),
            ]
        );
        assert_eq!(
            disabled_buttons(&last),
            [
                ("vibecord:page:2".to_owned(), false),
                ("vibecord:page:3".to_owned(), true),
            ]
        );
        assert_eq!(beyond, last);
    }

    #[test]
    fn editor_holds_typed_settings_only() {
        let modal = editor(&state(true), Snowflake(9), 0).unwrap();

        assert_eq!(editor(&state(true), Snowflake(9), 1), None);

        assert_eq!(modal.custom_id, "vibecord:save:sample:9");
        assert_eq!(modal.components.len(), 2);
        assert_eq!(
            modal.components[0]["components"][0]["custom_id"],
            json!("cache_size")
        );
        assert_eq!(modal.components[0]["components"][0]["value"], json!("10"));
        assert_eq!(
            modal.components[0]["components"][0]["label"],
            json!("Cache size (1–100)")
        );
    }

    #[test]
    fn many_typed_settings_are_edited_page_by_page() {
        let wordy = PluginState {
            meta: &WORDY,
            enabled: true,
            faulted: false,
            fault: None,
            settings: PluginSettings::defaults(WORDY.settings),
        };
        let states = [wordy.clone()];

        let panel = plugin(&wordy, &states, None);
        let second = editor(&wordy, Snowflake(9), 1).unwrap();
        let keys: Vec<&Value> = second
            .components
            .iter()
            .map(|row| &row["components"][0]["custom_id"])
            .collect();

        assert_eq!(
            custom_ids(&panel),
            vec![
                "vibecord:open",
                "vibecord:enable:wordy:off",
                "vibecord:edit:wordy:0",
                "vibecord:edit:wordy:1",
                "vibecord:page:0",
            ]
        );
        assert!(!panel.content.contains("do not fit"));
        assert_eq!(editor(&wordy, Snowflake(9), 0).unwrap().components.len(), 5);
        assert_eq!(keys, [&json!("f"), &json!("g")]);
        assert_eq!(second.title, "Wordy settings 2/2");
        assert_eq!(
            Action::parse("vibecord:edit:wordy:1", &[]),
            Some(Action::Edit {
                plugin: "wordy".into(),
                page: 1
            })
        );
        assert_eq!(
            Action::parse("vibecord:edit:wordy", &[]),
            Some(Action::Edit {
                plugin: "wordy".into(),
                page: 0
            })
        );
    }

    #[test]
    fn typed_values_follow_the_setting_kind() {
        assert_eq!(typed_value(&META.settings[1], " 42 "), json!(42));
        assert_eq!(typed_value(&META.settings[1], "many"), json!("many"));
    }
}
