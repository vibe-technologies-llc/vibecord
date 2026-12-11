use vibecord_control::{AboutView, PluginView, SettingKindView, setting_label};

pub const LINK_ORIGIN: &str = "https://vibecord.invalid/";
pub const SETTINGS_ARGUMENT: &str = "settingsUrl";
pub const BACK_ARGUMENT: &str = "backUrl";
pub const CONFIG_ARGUMENT: &str = "configUrl";
pub const DATA_ARGUMENT: &str = "dataUrl";

const PLUGINS_PATH: &str = "plugins";
const PLUGIN_PATH: &str = "plugin/";
const CONFIG_PATH: &str = "open/config";
const DATA_PATH: &str = "open/data";
const FAULTED_NOTE: &str = "Stopped after a fault this session.";
const INJECT_DESCRIPTION: &str = "Draws this page and vibecord's other hooks inside Discord. A change applies at the next launch; once it is off, this page stays away until enabled is set back to true under [inject] in config.toml.";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PageLink {
    Plugins,
    Plugin(String),
    OpenConfig,
    OpenData,
}

impl PageLink {
    pub fn parse(url: &str) -> Option<Self> {
        let path = url.strip_prefix(LINK_ORIGIN)?;

        match path {
            PLUGINS_PATH => Some(Self::Plugins),
            CONFIG_PATH => Some(Self::OpenConfig),
            DATA_PATH => Some(Self::OpenData),
            _ => path
                .strip_prefix(PLUGIN_PATH)
                .filter(|id| !id.is_empty() && !id.contains('/'))
                .map(|id| Self::Plugin(id.to_owned())),
        }
    }

    pub fn url(&self) -> String {
        let path = match self {
            Self::Plugins => PLUGINS_PATH.to_owned(),
            Self::Plugin(id) => format!("{PLUGIN_PATH}{id}"),
            Self::OpenConfig => CONFIG_PATH.to_owned(),
            Self::OpenData => DATA_PATH.to_owned(),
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
        format!("{FAULTED_NOTE} {description}")
    } else {
        description
    }
}

pub fn card_description(plugin: &PluginView, linked: bool) -> String {
    let description = described(plugin);

    if linked && !plugin.settings.is_empty() {
        format!("{description} {}", link("Settings", SETTINGS_ARGUMENT))
    } else {
        description
    }
}

pub fn elsewhere(plugin: &PluginView) -> Vec<String> {
    plugin
        .settings
        .iter()
        .filter(|setting| setting.kind != SettingKindView::Bool)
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

pub fn open_description(plugin: &PluginView, linked: bool) -> String {
    let mut parts = vec![described(plugin)];

    let elsewhere = elsewhere(plugin);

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

pub fn status_heading(about: Option<&AboutView>, plugins: &[PluginView]) -> String {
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

    parts.join(" · ")
}

pub fn shown_plugin<'a>(plugins: &'a [PluginView], open: Option<&str>) -> Option<&'a PluginView> {
    let open = open?;

    plugins.iter().find(|plugin| plugin.id == open)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use serde_json::Value;
    use vibecord_control::SettingView;

    use super::*;

    fn plugin(settings: &[(&str, SettingKindView)]) -> PluginView {
        PluginView {
            id: "message-logger".into(),
            name: "Message Logger".into(),
            description: "Keeps {deleted} messages.".into(),
            enabled: true,
            faulted: false,
            settings: settings
                .iter()
                .map(|(key, kind)| SettingView {
                    key: (*key).into(),
                    description: String::new(),
                    kind: kind.clone(),
                    value: Value::Null,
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
        let with = plugin(&[("log_deletes", SettingKindView::Bool)]);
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
            ("log_deletes", SettingKindView::Bool),
            ("cache_size", SettingKindView::Integer { min: 1, max: 9 }),
        ]);
        let three = plugin(&[
            ("cache_size", SettingKindView::Integer { min: 1, max: 9 }),
            ("deleted_style", SettingKindView::Choice { options: vec![] }),
            ("deleted_marker", SettingKindView::Text),
        ]);

        assert_eq!(
            open_description(&one, true),
            "Keeps (deleted) messages. Cache size is changed with /vibecord. [Back to all plugins]({backUrl})"
        );
        assert_eq!(
            open_description(&three, false),
            "Keeps (deleted) messages. Cache size, Deleted style and Deleted marker are changed with /vibecord."
        );
    }

    #[test]
    fn the_status_heading_counts_plugins_and_names_a_fault() {
        let about = AboutView {
            version: "0.3.0".into(),
            inject: true,
            config_file: PathBuf::from("config.toml"),
            data_dir: PathBuf::from("data"),
        };
        let mut plugins = vec![plugin(&[]), plugin(&[])];

        plugins[1].enabled = false;

        assert_eq!(
            status_heading(Some(&about), &plugins),
            "vibecord 0.3.0 · 1 of 2 plugins on"
        );

        plugins[0].faulted = true;

        assert_eq!(
            status_heading(None, &plugins),
            "vibecord · 1 of 2 plugins on · Message Logger stopped after a fault"
        );
        assert!(card_description(&plugins[0], false).starts_with(FAULTED_NOTE));
    }
}
