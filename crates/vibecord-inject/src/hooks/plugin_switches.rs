use std::{sync::Arc, time::Duration};

use serde_json::Value;
use vibecord_control::{PluginView, Request, Response, SettingView};

use super::control_feed::{Feed, Pace, fire, redraw};

const PACE: Pace = Pace {
    fresh_for: Duration::from_secs(2),
    retry_after: Duration::from_secs(2),
};
const CLICK_TIMEOUT: Duration = Duration::from_millis(100);

static PLUGINS: Feed<Vec<PluginView>> = Feed::new("plugins", PACE, || Request::List, listed);

fn listed(response: Response) -> Option<Vec<PluginView>> {
    match response {
        Response::Plugins { plugins } => Some(plugins),
        _ => None,
    }
}

fn running<'a>(plugins: &'a [PluginView], id: &str) -> Option<&'a PluginView> {
    plugins
        .iter()
        .find(|plugin| plugin.id == id)
        .filter(|plugin| plugin.enabled && !plugin.faulted)
}

fn shown_setting<'a>(plugins: &'a [PluginView], id: &str, key: &str) -> Option<&'a SettingView> {
    running(plugins, id)?
        .settings
        .iter()
        .find(|setting| setting.key == key && setting.shown)
}

fn switched_on(plugins: &[PluginView], id: &str, key: &str) -> bool {
    shown_setting(plugins, id, key).is_some_and(|setting| setting.value == Value::Bool(true))
}

fn text(plugins: &[PluginView], id: &str, key: &str) -> Option<String> {
    shown_setting(plugins, id, key)?
        .value
        .as_str()
        .map(str::to_owned)
}

pub fn plugins() -> Option<Arc<Vec<PluginView>>> {
    PLUGINS.latest()
}

pub fn is_on(plugin: &str) -> bool {
    PLUGINS
        .latest()
        .is_some_and(|plugins| running(&plugins, plugin).is_some())
}

pub fn was_last_on(plugin: &str) -> bool {
    PLUGINS
        .last_known()
        .is_some_and(|plugins| running(&plugins, plugin).is_some())
}

pub fn is_switched_on(plugin: &str, setting: &str) -> bool {
    PLUGINS
        .latest()
        .is_some_and(|plugins| switched_on(&plugins, plugin, setting))
}

pub fn text_setting(plugin: &str, setting: &str) -> Option<String> {
    text(&PLUGINS.latest()?, plugin, setting)
}

pub fn is_on_now(plugin: &str) -> bool {
    PLUGINS
        .latest_or_ask(CLICK_TIMEOUT)
        .is_some_and(|plugins| running(&plugins, plugin).is_some())
}

pub fn is_switched_on_now(plugin: &str, setting: &str) -> bool {
    PLUGINS
        .latest_or_ask(CLICK_TIMEOUT)
        .is_some_and(|plugins| switched_on(&plugins, plugin, setting))
}

pub fn refresh_in_background() {
    PLUGINS.refresh();
}

fn replace(plugins: &mut [PluginView], changed: PluginView) {
    if let Some(known) = plugins.iter_mut().find(|known| known.id == changed.id) {
        *known = changed;
    }
}

fn change(name: &'static str, request: Request) {
    fire(name, request, |response| match response {
        Some(Response::Changed { plugin, .. }) => {
            if PLUGINS.edit(|plugins| replace(plugins, plugin)) {
                redraw();
            }
        }

        _ => PLUGINS.expire(),
    });
}

pub fn set_enabled(plugin: &str, enabled: bool) {
    PLUGINS.edit(|plugins| {
        if let Some(known) = plugins.iter_mut().find(|known| known.id == plugin) {
            known.enabled = enabled;
        }
    });

    change(
        "switching a plugin",
        Request::SetEnabled {
            plugin: plugin.to_owned(),
            enabled,
        },
    );
}

pub fn set_value(plugin: &str, key: &str, value: Value) {
    PLUGINS.edit(|plugins| {
        if let Some(setting) = plugins
            .iter_mut()
            .find(|known| known.id == plugin)
            .and_then(|known| known.settings.iter_mut().find(|setting| setting.key == key))
        {
            setting.value.clone_from(&value);
        }
    });

    change(
        "changing a setting",
        Request::SetValue {
            plugin: plugin.to_owned(),
            key: key.to_owned(),
            value,
        },
    );
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use vibecord_control::{SettingKindView, SettingView};

    use super::*;

    fn plugin(id: &str, enabled: bool, faulted: bool) -> PluginView {
        PluginView {
            id: id.into(),
            name: id.into(),
            description: String::new(),
            enabled,
            required: false,
            faulted,
            fault: None,
            settings: Vec::new(),
        }
    }

    fn setting(key: &str, kind: SettingKindView, value: Value) -> SettingView {
        SettingView {
            key: key.into(),
            description: String::new(),
            kind,
            value,
            shown: true,
        }
    }

    #[test]
    fn only_plugins_that_are_on_and_did_not_fault_count() {
        let plugins = [
            plugin("always-trust", true, false),
            plugin("bypass-pin-prompt", false, false),
            plugin("message-logger", true, true),
        ];

        assert!(running(&plugins, "always-trust").is_some());
        assert!(running(&plugins, "bypass-pin-prompt").is_none());
        assert!(running(&plugins, "message-logger").is_none());
        assert!(running(&plugins, "missing").is_none());
    }

    #[test]
    fn switches_and_texts_are_read_by_their_kind() {
        let mut always_trust = plugin("always-trust", true, false);

        always_trust.settings = vec![
            setting(
                "domain",
                SettingKindView::Bool { default: false },
                json!(true),
            ),
            setting(
                "file",
                SettingKindView::Bool { default: false },
                json!(false),
            ),
            setting(
                "note",
                SettingKindView::Text {
                    default: String::new(),
                },
                json!("true"),
            ),
        ];

        let plugins = [always_trust];

        assert!(switched_on(&plugins, "always-trust", "domain"));
        assert!(!switched_on(&plugins, "always-trust", "file"));
        assert!(!switched_on(&plugins, "always-trust", "note"));
        assert!(!switched_on(&plugins, "always-trust", "missing"));
        assert_eq!(
            text(&plugins, "always-trust", "note").as_deref(),
            Some("true")
        );
        assert_eq!(text(&plugins, "always-trust", "domain"), None);
    }

    #[test]
    fn a_setting_that_is_not_shown_counts_as_off() {
        let hidden = |setting: SettingView| SettingView {
            shown: false,
            ..setting
        };
        let mut quotes = plugin("loading-quotes", true, false);

        quotes.settings = vec![
            hidden(setting(
                "preset_quotes",
                SettingKindView::Bool { default: true },
                json!(true),
            )),
            hidden(setting(
                "custom_quotes",
                SettingKindView::Text {
                    default: String::new(),
                },
                json!("hello"),
            )),
        ];

        let plugins = [quotes];

        assert!(!switched_on(&plugins, "loading-quotes", "preset_quotes"));
        assert_eq!(text(&plugins, "loading-quotes", "custom_quotes"), None);
    }

    #[test]
    fn a_changed_plugin_takes_its_own_place() {
        let mut plugins = [
            plugin("always-trust", true, false),
            plugin("read-all", false, false),
        ];

        replace(&mut plugins, plugin("read-all", true, false));
        replace(&mut plugins, plugin("missing", true, false));

        assert!(running(&plugins, "always-trust").is_some());
        assert!(running(&plugins, "read-all").is_some());
        assert!(running(&plugins, "missing").is_none());
    }
}
