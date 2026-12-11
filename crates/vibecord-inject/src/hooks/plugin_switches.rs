use std::{
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant},
};

use parking_lot::Mutex;
use tracing::warn;
use vibecord_control::{Client, PluginView};

const FRESH_FOR: Duration = Duration::from_secs(2);
const CONTROL_TIMEOUT: Duration = Duration::from_millis(250);
const REFRESH_THREAD: &str = "vibecord-switches";

struct Known {
    on: Vec<String>,
    fetched: Instant,
}

static KNOWN: Mutex<Option<Known>> = Mutex::new(None);
static REFRESHING: AtomicBool = AtomicBool::new(false);

fn running(plugin: &PluginView) -> bool {
    plugin.enabled && !plugin.faulted
}

fn running_ids(plugins: &[PluginView]) -> Vec<String> {
    plugins
        .iter()
        .filter(|plugin| running(plugin))
        .map(|plugin| plugin.id.clone())
        .collect()
}

pub fn is_on(plugin: &str) -> bool {
    let (on, stale) = match KNOWN.lock().as_ref() {
        Some(known) => (
            known.on.iter().any(|id| id == plugin),
            known.fetched.elapsed() >= FRESH_FOR,
        ),
        None => (false, true),
    };

    if stale {
        refresh_in_background();
    }

    on
}

pub fn learn(plugins: &[PluginView]) {
    *KNOWN.lock() = Some(Known {
        on: running_ids(plugins),
        fetched: Instant::now(),
    });
}

pub fn learn_one(plugin: &PluginView) {
    let mut known = KNOWN.lock();

    let Some(known) = known.as_mut() else {
        return;
    };

    known.on.retain(|id| *id != plugin.id);
    if running(plugin) {
        known.on.push(plugin.id.clone());
    }
}

pub fn refresh_in_background() {
    if REFRESHING.swap(true, Ordering::AcqRel) {
        return;
    }

    let spawned = thread::Builder::new()
        .name(REFRESH_THREAD.into())
        .spawn(|| {
            refresh();
            REFRESHING.store(false, Ordering::Release);
        });

    if let Err(error) = spawned {
        warn!(%error, "starting the plugin switch refresh failed");
        REFRESHING.store(false, Ordering::Release);
    }
}

fn refresh() {
    match Client::from_env(CONTROL_TIMEOUT).and_then(|mut client| client.plugins()) {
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
    use super::*;

    fn plugin(id: &str, enabled: bool, faulted: bool) -> PluginView {
        PluginView {
            id: id.into(),
            name: id.into(),
            description: String::new(),
            enabled,
            faulted,
            settings: Vec::new(),
        }
    }

    #[test]
    fn only_plugins_that_are_on_and_did_not_fault_count() {
        let plugins = [
            plugin("always-trust", true, false),
            plugin("bypass-pin-prompt", false, false),
            plugin("message-logger", true, true),
        ];

        assert_eq!(running_ids(&plugins), ["always-trust"]);
    }
}
