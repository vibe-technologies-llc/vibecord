use serde_json::Value;
use vibecord_control::{
    AboutView, ChoiceOption, FaultView, PluginView, SettingKindView, SettingView, UpdateStage,
    setting_label,
};

pub const LINK_ORIGIN: &str = "https://vibecord.invalid/";
pub const SETTINGS_ARGUMENT: &str = "settingsUrl";
pub const BACK_ARGUMENT: &str = "backUrl";
pub const CONFIG_ARGUMENT: &str = "configUrl";
pub const DATA_ARGUMENT: &str = "dataUrl";
pub const UPDATE_ARGUMENT: &str = "updateUrl";
pub const DOWN_MORE_ARGUMENT: &str = "downMoreUrl";
pub const DOWN_ARGUMENT: &str = "downUrl";
pub const UP_ARGUMENT: &str = "upUrl";
pub const UP_MORE_ARGUMENT: &str = "upMoreUrl";
pub const RESET_ARGUMENT: &str = "resetUrl";

const PLUGINS_PATH: &str = "plugins";
const PLUGIN_PATH: &str = "plugin/";
const CONFIG_PATH: &str = "open/config";
const DATA_PATH: &str = "open/data";
const SET_PATH: &str = "set/";
const UPDATE_PATH: &str = "update";
const MINUS: char = '\u{2212}';
const EMPTY_TEXT: &str = "empty";
const TEXT_SHOWN_CHARACTERS: usize = 48;
const TEXT_FIELD_NOTE: &str =
    "Type a new value in the field below; it is saved a second after you stop typing.";
const FAULTED_NOTE: &str = "Stopped after a fault this session.";
const RESTART_NOTE: &str = "Switch it on to start it again.";
const STAYS_OFF_NOTE: &str = "It stays off until Discord restarts.";
const REQUIRED_NOTE: &str = "Always on.";
const INJECT_DESCRIPTION: &str = "Draws this page and vibecord's other hooks inside Discord. A change applies at the next launch; once it is off, this page stays away until enabled is set back to true under [inject] in config.toml.";

pub const THEMES_HEADING: &str = "Themes";
pub const THEMES_STUB: &[&str] = &[
    "Theming is not built yet.",
    "Phoenix draws with the colours of its built-in theme file; this page will restyle them \
     once vibecord's theming lands.",
];
const VIBECORD_TERM: &str = "vibecord";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Combined,
    Plugins,
    Themes,
    About,
}

impl Role {
    pub fn section(rows: usize) -> &'static [Self] {
        match rows {
            0 => &[],
            1 => &[Self::Combined],
            2 => &[Self::Plugins, Self::About],
            _ => &[Self::Plugins, Self::Themes, Self::About],
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Self::Combined => "vibecord",
            Self::Plugins => "Plugins",
            Self::Themes => "Themes",
            Self::About => "About",
        }
    }

    pub fn title_key(self) -> &'static str {
        match self {
            Self::Combined => "VIBECORD_SETTINGS",
            Self::Plugins => "VIBECORD_SETTINGS_PLUGINS",
            Self::Themes => "VIBECORD_SETTINGS_THEMES",
            Self::About => "VIBECORD_SETTINGS_ABOUT",
        }
    }

    pub fn icon(self) -> &'static str {
        match self {
            Self::Combined | Self::Plugins => "PuzzlePiece",
            Self::Themes => "PaintPalette",
            Self::About => "CircleInformation",
        }
    }

    pub fn lists_plugins(self) -> bool {
        matches!(self, Self::Combined | Self::Plugins)
    }

    pub fn matches_by_name(self, query: &str) -> bool {
        let query = query.trim().to_lowercase();

        query.is_empty()
            || self.title().to_lowercase().contains(&query)
            || VIBECORD_TERM.contains(&query)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PageLink {
    Plugins,
    Plugin(String),
    OpenConfig,
    OpenData,
    Update,
    SetNumber {
        plugin: String,
        key: String,
        value: i64,
    },
}

fn path_segment(text: &str) -> Option<&str> {
    (!text.is_empty()).then_some(text)
}

impl PageLink {
    pub fn parse(url: &str) -> Option<Self> {
        let path = url.strip_prefix(LINK_ORIGIN)?;

        match path {
            PLUGINS_PATH => Some(Self::Plugins),
            CONFIG_PATH => Some(Self::OpenConfig),
            DATA_PATH => Some(Self::OpenData),
            UPDATE_PATH => Some(Self::Update),

            _ => {
                if let Some(target) = path.strip_prefix(SET_PATH) {
                    return Self::parse_set(target);
                }

                path.strip_prefix(PLUGIN_PATH)
                    .filter(|id| !id.is_empty() && !id.contains('/'))
                    .map(|id| Self::Plugin(id.to_owned()))
            }
        }
    }

    fn parse_set(target: &str) -> Option<Self> {
        let mut parts = target.split('/');

        let plugin = path_segment(parts.next()?)?;
        let key = path_segment(parts.next()?)?;
        let value = parts.next()?.parse().ok()?;

        parts.next().is_none().then(|| Self::SetNumber {
            plugin: plugin.to_owned(),
            key: key.to_owned(),
            value,
        })
    }

    pub fn url(&self) -> String {
        let path = match self {
            Self::Plugins => PLUGINS_PATH.to_owned(),
            Self::Plugin(id) => format!("{PLUGIN_PATH}{id}"),
            Self::OpenConfig => CONFIG_PATH.to_owned(),
            Self::OpenData => DATA_PATH.to_owned(),
            Self::Update => UPDATE_PATH.to_owned(),
            Self::SetNumber { plugin, key, value } => format!("{SET_PATH}{plugin}/{key}/{value}"),
        };

        format!("{LINK_ORIGIN}{path}")
    }
}

pub fn rich_escape(text: &str) -> String {
    text.replace('{', "(").replace('}', ")")
}

fn link(label: &str, argument: &str) -> String {
    format!("[{label}]({{{argument}}})")
}

fn described(plugin: &PluginView) -> String {
    let description = rich_escape(&plugin.description);

    if plugin.faulted {
        format!("{} {description}", fault_note(plugin.fault.as_ref()))
    } else if plugin.required {
        format!("{REQUIRED_NOTE} {description}")
    } else {
        description
    }
}

fn fault_note(fault: Option<&FaultView>) -> String {
    let Some(fault) = fault else {
        return FAULTED_NOTE.to_owned();
    };

    let crash = format!("Stopped after a crash in {}", rich_escape(&fault.hook));
    let next = if fault.can_restart {
        RESTART_NOTE
    } else {
        STAYS_OFF_NOTE
    };

    match fault.message.as_str() {
        "" => format!("{crash}. {next}"),
        message => format!("{crash}: {}. {next}", rich_escape(message)),
    }
}

pub fn switched_on(plugin: &PluginView) -> bool {
    plugin.enabled && !plugin.faulted
}

pub fn card_description(plugin: &PluginView, linked: bool) -> String {
    let description = described(plugin);

    if linked && !plugin.settings.is_empty() {
        format!("{description} {}", link("Settings", SETTINGS_ARGUMENT))
    } else {
        description
    }
}

pub fn elsewhere(plugin: &PluginView, text_fields: bool) -> Vec<String> {
    plugin
        .settings
        .iter()
        .filter(|setting| {
            !text_fields && setting.shown && matches!(setting.kind, SettingKindView::Text { .. })
        })
        .map(|setting| setting_label(&setting.key))
        .collect()
}

fn listed_names(names: &[String]) -> String {
    match names {
        [] => String::new(),
        [only] => only.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

pub fn open_description(plugin: &PluginView, linked: bool, text_fields: bool) -> String {
    let mut parts = vec![described(plugin)];

    let elsewhere = elsewhere(plugin, text_fields);

    if !elsewhere.is_empty() {
        let verb = if elsewhere.len() == 1 { "is" } else { "are" };

        parts.push(format!(
            "{} {verb} changed with /vibecord.",
            listed_names(&elsewhere)
        ));
    }

    if linked {
        parts.push(link("Back to all plugins", BACK_ARGUMENT));
    }

    parts.join(" ")
}

pub fn steps(min: i64, max: i64) -> [i64; 2] {
    let span = max.saturating_sub(min).max(1);
    let small = 10_i64.pow(span.ilog10().saturating_sub(2));

    [small, small.saturating_mul(10)]
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NumberLink {
    pub argument: &'static str,
    pub value: i64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NumberRow {
    pub label: String,
    pub description: String,
    pub links: Vec<NumberLink>,
}

pub fn number_row(setting: &SettingView, linked: bool) -> Option<NumberRow> {
    let SettingKindView::Integer { min, max, default } = setting.kind else {
        return None;
    };
    let value = setting.value.as_i64()?;

    let [small, large] = steps(min, max);

    let wanted = [
        (DOWN_MORE_ARGUMENT, value.saturating_sub(large)),
        (DOWN_ARGUMENT, value.saturating_sub(small)),
        (UP_ARGUMENT, value.saturating_add(small)),
        (UP_MORE_ARGUMENT, value.saturating_add(large)),
    ];

    let mut links: Vec<NumberLink> = Vec::new();
    let mut labels = Vec::new();

    for (argument, target) in wanted {
        let target = target.clamp(min, max);

        if !linked || target == value || links.iter().any(|link| link.value == target) {
            continue;
        }

        let change = target - value;
        let label = if change < 0 {
            format!("{MINUS}{}", change.unsigned_abs())
        } else {
            format!("+{change}")
        };

        links.push(NumberLink {
            argument,
            value: target,
        });
        labels.push(link(&label, argument));
    }

    if linked && default != value && (min..=max).contains(&default) {
        links.push(NumberLink {
            argument: RESET_ARGUMENT,
            value: default,
        });
        labels.push(link(&format!("Default: {default}"), RESET_ARGUMENT));
    }

    let mut description = format!("{} From {min} to {max}.", rich_escape(&setting.description));

    if !labels.is_empty() {
        description = format!("{description} {}", labels.join(" · "));
    }

    Some(NumberRow {
        label: format!("{}: {value}", setting_label(&setting.key)),
        description,
        links,
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TextRow {
    pub label: String,
    pub description: String,
    pub changed: bool,
    pub default: String,
}

fn shown_text(text: &str) -> String {
    if text.is_empty() {
        return EMPTY_TEXT.to_owned();
    }

    let mut characters = text.chars();

    let shown: String = characters.by_ref().take(TEXT_SHOWN_CHARACTERS).collect();

    if characters.next().is_some() {
        format!("“{shown}…”")
    } else {
        format!("“{shown}”")
    }
}

pub fn text_row(setting: &SettingView) -> Option<TextRow> {
    let SettingKindView::Text { default } = &setting.kind else {
        return None;
    };
    let value = setting.value.as_str()?;

    let changed = value != default;
    let mut description = format!("{} {TEXT_FIELD_NOTE}", rich_escape(&setting.description));

    if changed {
        description = format!(
            "{description} Turn this off for the default, {}.",
            rich_escape(&shown_text(default))
        );
    }

    Some(TextRow {
        label: format!("{}: {}", setting_label(&setting.key), shown_text(value)),
        description,
        changed,
        default: default.clone(),
    })
}

pub fn option_label(setting: &SettingView, option: &ChoiceOption) -> String {
    format!("{}: {}", setting_label(&setting.key), option.label)
}

pub fn list_toggled(setting: &SettingView, options: &[ChoiceOption], flipped: &str) -> Value {
    let selected = |value: &str| {
        let chosen = setting
            .value
            .as_array()
            .is_some_and(|items| items.iter().any(|item| item.as_str() == Some(value)));

        chosen != (value == flipped)
    };

    Value::Array(
        options
            .iter()
            .filter(|option| selected(&option.value))
            .map(|option| Value::String(option.value.clone()))
            .collect(),
    )
}

pub fn list_contains(setting: &SettingView, option: &str) -> bool {
    setting
        .value
        .as_array()
        .is_some_and(|items| items.iter().any(|item| item.as_str() == Some(option)))
}

pub fn inject_description(linked: bool) -> String {
    if !linked {
        return INJECT_DESCRIPTION.to_owned();
    }

    format!(
        "{INJECT_DESCRIPTION} {} · {}",
        link("Open config.toml", CONFIG_ARGUMENT),
        link("Open the data folder", DATA_ARGUMENT)
    )
}

pub fn update_description(stage: &UpdateStage, linked: bool) -> String {
    let description = rich_escape(&stage.description());

    match stage.action().filter(|_| linked) {
        Some(label) => format!("{description} {}", link(label, UPDATE_ARGUMENT)),
        None => description,
    }
}

pub fn status_heading(about: Option<&AboutView>, plugins: &[PluginView], now_ms: i64) -> String {
    let on = plugins.iter().filter(|plugin| plugin.enabled).count();
    let faulted: Vec<&str> = plugins
        .iter()
        .filter(|plugin| plugin.faulted)
        .map(|plugin| plugin.name.as_str())
        .collect();

    let name = match about {
        Some(about) => format!("vibecord {}", about.version),
        None => "vibecord".to_owned(),
    };

    let mut parts = vec![name, format!("{on} of {} plugins on", plugins.len())];

    match faulted[..] {
        [] => {}
        [only] => parts.push(format!("{only} stopped after a fault")),
        _ => parts.push(format!("{} plugins stopped after a fault", faulted.len())),
    }

    if let Some(sync) = about.and_then(|about| about.sync.as_ref()) {
        parts.push(rich_escape(&sync.description(now_ms)));
    }

    parts.join(" · ")
}

pub fn shown_plugin<'a>(plugins: &'a [PluginView], open: Option<&str>) -> Option<&'a PluginView> {
    let open = open?;

    plugins.iter().find(|plugin| plugin.id == open)
}

#[cfg(test)]
mod role_tests {
    use super::*;

    #[test]
    fn the_section_rows_are_found_by_their_own_names() {
        assert!(Role::About.matches_by_name(""));
        assert!(Role::About.matches_by_name(" abo "));
        assert!(Role::Themes.matches_by_name("vibe"));
        assert!(!Role::Themes.matches_by_name("billing"));
        assert!(Role::Plugins.lists_plugins());
        assert!(!Role::About.lists_plugins());
    }

    #[test]
    fn a_short_section_keeps_plugins_and_about_before_themes() {
        assert_eq!(Role::section(0), []);
        assert_eq!(Role::section(1), [Role::Combined]);
        assert_eq!(Role::section(2), [Role::Plugins, Role::About]);
        assert_eq!(Role::section(3), [Role::Plugins, Role::Themes, Role::About]);
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use serde_json::Value;
    use vibecord_control::{SettingView, SyncFailureView, SyncView};

    use super::*;

    fn plugin(settings: &[(&str, SettingKindView)]) -> PluginView {
        PluginView {
            id: "message-logger".into(),
            name: "Message Logger".into(),
            description: "Keeps {deleted} messages.".into(),
            enabled: true,
            required: false,
            faulted: false,
            fault: None,
            settings: settings
                .iter()
                .map(|(key, kind)| SettingView {
                    key: (*key).into(),
                    description: String::new(),
                    kind: kind.clone(),
                    value: Value::Null,
                    shown: true,
                })
                .collect(),
        }
    }

    #[test]
    fn links_round_trip_and_foreign_links_are_left_alone() {
        for link in [
            PageLink::Plugins,
            PageLink::Plugin("read-all".into()),
            PageLink::OpenConfig,
            PageLink::OpenData,
            PageLink::Update,
        ] {
            assert_eq!(PageLink::parse(&link.url()), Some(link));
        }

        assert_eq!(PageLink::parse("https://discord.com/plugins"), None);
        assert_eq!(PageLink::parse(&format!("{LINK_ORIGIN}plugin/")), None);
        assert_eq!(PageLink::parse(&format!("{LINK_ORIGIN}plugin/a/b")), None);
        assert_eq!(PageLink::parse(&format!("{LINK_ORIGIN}elsewhere")), None);
    }

    #[test]
    fn a_card_links_its_settings_only_when_it_has_some() {
        let with = plugin(&[("log_deletes", SettingKindView::Bool { default: false })]);
        let without = plugin(&[]);

        assert_eq!(
            card_description(&with, true),
            "Keeps (deleted) messages. [Settings]({settingsUrl})"
        );
        assert_eq!(card_description(&with, false), "Keeps (deleted) messages.");
        assert_eq!(
            card_description(&without, true),
            "Keeps (deleted) messages."
        );
    }

    #[test]
    fn the_open_view_names_the_settings_kept_on_the_panel_and_links_back() {
        let one = plugin(&[
            ("log_deletes", SettingKindView::Bool { default: false }),
            (
                "cache_size",
                SettingKindView::Integer {
                    min: 1,
                    max: 9,
                    default: 5,
                },
            ),
        ]);
        let three = plugin(&[
            (
                "cache_size",
                SettingKindView::Integer {
                    min: 1,
                    max: 9,
                    default: 5,
                },
            ),
            (
                "deleted_style",
                SettingKindView::Choice {
                    default: String::new(),
                    options: vec![],
                },
            ),
            (
                "deleted_marker",
                SettingKindView::Text {
                    default: String::new(),
                },
            ),
        ]);

        assert_eq!(
            open_description(&one, true, false),
            "Keeps (deleted) messages. [Back to all plugins]({backUrl})"
        );
        assert_eq!(
            open_description(&three, false, false),
            "Keeps (deleted) messages. Deleted marker is changed with /vibecord."
        );
        assert_eq!(
            open_description(&three, false, true),
            "Keeps (deleted) messages."
        );
    }

    #[test]
    fn a_text_row_shows_the_value_and_offers_the_default() {
        let setting = |value: &str| SettingView {
            key: "deleted_marker".into(),
            description: "Marks {deleted} lines.".into(),
            kind: SettingKindView::Text {
                default: "(deleted)".into(),
            },
            value: Value::String(value.into()),
            shown: true,
        };

        let default = text_row(&setting("(deleted)")).unwrap();
        let changed = text_row(&setting("")).unwrap();
        let long = text_row(&setting(&"x".repeat(60))).unwrap();

        assert_eq!(default.label, "Deleted marker: “(deleted)”");
        assert!(!default.changed);
        assert_eq!(
            default.description,
            format!("Marks (deleted) lines. {TEXT_FIELD_NOTE}")
        );
        assert_eq!(changed.label, "Deleted marker: empty");
        assert!(changed.changed);
        assert!(
            changed
                .description
                .ends_with("Turn this off for the default, “(deleted)”.")
        );
        assert_eq!(
            long.label,
            format!("Deleted marker: “{}…”", "x".repeat(TEXT_SHOWN_CHARACTERS))
        );
    }

    #[test]
    fn every_update_stage_reads_in_words_with_its_link() {
        let commit = || "c489c16f00dfeed".to_owned();
        let check = "[Check now]({updateUrl})";
        let update = "[Update now]({updateUrl})";

        let stages = [
            (
                UpdateStage::Unchecked,
                "No check for updates has been made yet.",
                Some(check),
            ),
            (
                UpdateStage::BuiltByHand,
                "This copy was built by hand, so it isn't updated automatically.",
                Some(update),
            ),
            (UpdateStage::Checking, "Checking for updates…", None),
            (UpdateStage::Current, "vibecord is up to date.", Some(check)),
            (
                UpdateStage::Available {
                    commit: commit(),
                    summary: "Fix {braces}".into(),
                },
                "A new version is available: c489c16, “Fix (braces)”.",
                Some(update),
            ),
            (
                UpdateStage::Building { commit: commit() },
                "Building version c489c16…",
                None,
            ),
            (
                UpdateStage::Ready { commit: commit() },
                "The new version, c489c16, is installed once Discord is closed.",
                None,
            ),
            (
                UpdateStage::Failed {
                    detail: "no {cargo}".into(),
                },
                "Updating failed: no (cargo)",
                Some(check),
            ),
        ];

        for (stage, words, offered) in stages {
            let linked = match offered {
                Some(offered) => format!("{words} {offered}"),
                None => words.to_owned(),
            };

            assert_eq!(update_description(&stage, true), linked);
            assert_eq!(update_description(&stage, false), words);
        }
    }

    #[test]
    fn the_status_heading_counts_plugins_and_names_a_fault() {
        let about = AboutView {
            version: "0.3.0".into(),
            inject: true,
            config_file: PathBuf::from("config.toml"),
            data_dir: PathBuf::from("data"),
            update: None,
            sync: None,
        };
        let synced = AboutView {
            sync: Some(SyncView {
                synced_at_ms: None,
                failure: Some(SyncFailureView {
                    reason: "no {answer}".to_owned(),
                    at_ms: 0,
                }),
            }),
            ..about.clone()
        };
        let mut plugins = vec![plugin(&[]), plugin(&[])];

        plugins[1].enabled = false;

        assert_eq!(
            status_heading(Some(&about), &plugins, 0),
            "vibecord 0.3.0 · 1 of 2 plugins on"
        );
        assert_eq!(
            status_heading(Some(&synced), &plugins, 120_000),
            "vibecord 0.3.0 · 1 of 2 plugins on · Sync failed 2 min ago: no (answer)"
        );

        plugins[0].faulted = true;

        assert_eq!(
            status_heading(None, &plugins, 0),
            "vibecord · 1 of 2 plugins on · Message Logger stopped after a fault"
        );
        assert!(card_description(&plugins[0], false).starts_with(FAULTED_NOTE));
        assert!(!switched_on(&plugins[0]));

        plugins[0].fault = Some(FaultView {
            hook: "on_dispatch".into(),
            message: "no {entry}".into(),
            can_restart: true,
        });

        assert!(card_description(&plugins[0], false).starts_with(
            "Stopped after a crash in on_dispatch: no (entry). Switch it on to start it again."
        ));

        plugins[1].required = true;

        assert!(card_description(&plugins[1], false).starts_with(REQUIRED_NOTE));
    }

    fn number(value: i64, min: i64, max: i64, default: i64) -> SettingView {
        SettingView {
            key: "image_storage_mb".into(),
            description: "How much to keep.".into(),
            kind: SettingKindView::Integer { min, max, default },
            value: Value::from(value),
            shown: true,
        }
    }

    #[test]
    fn steps_follow_the_range() {
        assert_eq!(steps(16, 8192), [10, 100]);
        assert_eq!(steps(0, 500), [1, 10]);
        assert_eq!(steps(1, 9), [1, 10]);
        assert_eq!(steps(5, 5), [1, 10]);
    }

    #[test]
    fn a_number_row_steps_within_its_range_and_resets_to_its_default() {
        let row = number_row(&number(256, 16, 8192, 256), true).unwrap();

        assert_eq!(row.label, "Image storage mb: 256");
        assert_eq!(
            row.description,
            "How much to keep. From 16 to 8192. [\u{2212}100]({downMoreUrl}) · [\u{2212}10]({downUrl}) · [+10]({upUrl}) · [+100]({upMoreUrl})"
        );
        assert_eq!(
            row.links.iter().map(|link| link.value).collect::<Vec<_>>(),
            [156, 246, 266, 356]
        );

        let near_the_floor = number_row(&number(20, 16, 8192, 256), true).unwrap();

        assert_eq!(
            near_the_floor
                .links
                .iter()
                .map(|link| (link.argument, link.value))
                .collect::<Vec<_>>(),
            [
                (DOWN_MORE_ARGUMENT, 16),
                (UP_ARGUMENT, 30),
                (UP_MORE_ARGUMENT, 120),
                (RESET_ARGUMENT, 256),
            ]
        );
        assert!(near_the_floor.description.ends_with(
            "[\u{2212}4]({downMoreUrl}) · [+10]({upUrl}) · [+100]({upMoreUrl}) · [Default: 256]({resetUrl})"
        ));
    }

    #[test]
    fn a_number_row_without_links_only_states_the_range() {
        let row = number_row(&number(3, 1, 9, 5), false).unwrap();

        assert_eq!(row.description, "How much to keep. From 1 to 9.");
        assert!(row.links.is_empty());
    }

    #[test]
    fn set_links_round_trip_and_refuse_malformed_paths() {
        let link = PageLink::SetNumber {
            plugin: "message-logger".into(),
            key: "log_size".into(),
            value: -3,
        };

        assert_eq!(PageLink::parse(&link.url()), Some(link));
        assert_eq!(PageLink::parse(&format!("{LINK_ORIGIN}set/a/b")), None);
        assert_eq!(PageLink::parse(&format!("{LINK_ORIGIN}set/a/b/x")), None);
        assert_eq!(PageLink::parse(&format!("{LINK_ORIGIN}set//b/1")), None);
        assert_eq!(PageLink::parse(&format!("{LINK_ORIGIN}set/a/b/1/2")), None);
    }

    #[test]
    fn a_list_row_flips_its_own_entry_in_option_order() {
        let options: Vec<ChoiceOption> = ["a", "b", "c"]
            .map(|value| ChoiceOption {
                value: value.to_owned(),
                label: value.to_uppercase(),
            })
            .to_vec();
        let setting = SettingView {
            key: "kinds".to_owned(),
            description: String::new(),
            kind: SettingKindView::List {
                default: Vec::new(),
                options: options.clone(),
            },
            value: serde_json::json!(["c", "a"]),
            shown: true,
        };

        assert!(list_contains(&setting, "a"));
        assert!(!list_contains(&setting, "b"));
        assert_eq!(
            list_toggled(&setting, &options, "b"),
            serde_json::json!(["a", "b", "c"])
        );
        assert_eq!(
            list_toggled(&setting, &options, "a"),
            serde_json::json!(["c"])
        );
        assert_eq!(option_label(&setting, &options[1]), "Kinds: B");
    }
}
