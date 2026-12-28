use std::{
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant},
};

use parking_lot::Mutex;
use serde_json::Value;
use tracing::warn;
use vibecord_control::{Client, PluginView, SettingView};

const FRESH_FOR: Duration = Duration::from_secs(2);
const CONTROL_TIMEOUT: Duration = Duration::from_millis(250);
const ASK_TIMEOUT: Duration = Duration::from_millis(100);
const REFRESH_THREAD: &str = "vibecord-switches";

#[derive(Clone, Debug, Default, PartialEq)]
struct Running {
    id: String,
    settings: Vec<(String, Value)>,
}

impl Running {
    fn value(&self, key: &str) -> Option<&Value> {
        self.settings
            .iter()
            .find(|(setting, _)| setting == key)
            .map(|(_, value)| value)
    }
}

struct Known {
    on: Vec<Running>,
    fetched: Instant,
}

static KNOWN: Mutex<Option<Known>> = Mutex::new(None);
static REFRESHING: AtomicBool = AtomicBool::new(false);

fn running(plugin: &PluginView) -> bool {
    plugin.enabled && !plugin.faulted
}

fn summarise(plugin: &PluginView) -> Running {
    let settings = plugin
        .settings
        .iter()
        .map(|setting| (setting.key.clone(), effective(setting)))
        .collect();

    Running {
        id: plugin.id.clone(),
        settings,
    }
}

fn effective(setting: &SettingView) -> Value {
    match setting.value {
        Value::Bool(_) if !setting.shown => Value::Bool(false),
        _ => setting.value.clone(),
    }
}

fn running_plugins(plugins: &[PluginView]) -> Vec<Running> {
    plugins
        .iter()
        .filter(|plugin| running(plugin))
        .map(summarise)
        .collect()
}

fn is_stale() -> bool {
    KNOWN
        .lock()
        .as_ref()
        .is_none_or(|known| known.fetched.elapsed() >= FRESH_FOR)
}

fn ask<T: Default>(question: impl FnOnce(&[Running]) -> T) -> T {
    if is_stale() && !REFRESHING.swap(true, Ordering::AcqRel) {
        refresh(ASK_TIMEOUT);
        REFRESHING.store(false, Ordering::Release);
    }

    KNOWN
        .lock()
        .as_ref()
        .map(|known| question(&known.on))
        .unwrap_or_default()
}

pub fn is_on(plugin: &str) -> bool {
    ask(|on| on.iter().any(|running| running.id == plugin))
}

pub fn is_on_without_waiting(plugin: &str) -> bool {
    if is_stale() {
        refresh_in_background();
    }

    KNOWN
        .lock()
        .as_ref()
        .is_some_and(|known| known.on.iter().any(|running| running.id == plugin))
}

pub fn is_switched_on_without_waiting(plugin: &str, setting: &str) -> bool {
    if is_stale() {
        refresh_in_background();
    }

    KNOWN.lock().as_ref().is_some_and(|known| {
        known.on.iter().any(|running| {
            running.id == plugin && running.value(setting) == Some(&Value::Bool(true))
        })
    })
}

pub fn is_switched_on(plugin: &str, setting: &str) -> bool {
    ask(|on| {
        on.iter().any(|running| {
            running.id == plugin && running.value(setting) == Some(&Value::Bool(true))
        })
    })
}

pub fn text_setting(plugin: &str, setting: &str) -> Option<String> {
    ask(|on| {
        on.iter()
            .find(|running| running.id == plugin)
            .and_then(|running| running.value(setting))
            .and_then(Value::as_str)
            .map(str::to_owned)
    })
}

pub fn learn(plugins: &[PluginView]) {
    *KNOWN.lock() = Some(Known {
        on: running_plugins(plugins),
        fetched: Instant::now(),
    });
}

pub fn learn_one(plugin: &PluginView) {
    let mut known = KNOWN.lock();

    let Some(known) = known.as_mut() else {
        return;
    };

    known.on.retain(|running| running.id != plugin.id);

    if running(plugin) {
        known.on.push(summarise(plugin));
    }
}

pub fn refresh_in_background() {
    if REFRESHING.swap(true, Ordering::AcqRel) {
        return;
    }

    let spawned = thread::Builder::new()
        .name(REFRESH_THREAD.into())
        .spawn(|| {
            refresh(CONTROL_TIMEOUT);
            REFRESHING.store(false, Ordering::Release);
        });

    if let Err(error) = spawned {
        warn!(%error, "starting the plugin switch refresh failed");
        REFRESHING.store(false, Ordering::Release);
    }
}

fn refresh(timeout: Duration) {
    match Client::from_env(timeout).and_then(|mut client| client.plugins()) {
        Ok(plugins) => learn(&plugins),

        Err(error) => {
            warn!(%error, "reading which plugins are on failed, so the last answer stands");

            let mut known = KNOWN.lock();
            let on = known.take().map(|known| known.on).unwrap_or_default();

            *known = Some(Known {
                on,
                fetched: Instant::now(),
            });
        }
    }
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

        let ids: Vec<String> = running_plugins(&plugins)
            .into_iter()
            .map(|running| running.id)
            .collect();

        assert_eq!(ids, ["always-trust"]);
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

        let running = summarise(&always_trust);

        assert_eq!(running.value("domain"), Some(&json!(true)));
        assert_eq!(running.value("file"), Some(&json!(false)));
        assert_eq!(running.value("note").and_then(Value::as_str), Some("true"));
        assert_eq!(running.value("missing"), None);
    }
}
