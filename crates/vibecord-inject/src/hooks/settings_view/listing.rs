use std::{
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

use parking_lot::Mutex;
use serde_json::Value;
use tracing::warn;
use vibecord_control::{AboutView, Client, PluginView, Request, Response, Saved};

use super::{
    super::{page_model::listed, plugin_switches},
    QUERY,
};

const LISTING_THREAD: &str = "vibecord-listing";
const CONTROL_TIMEOUT: Duration = Duration::from_millis(250);
const PLUGINS_FRESH_FOR: Duration = Duration::from_secs(2);
static PLUGINS: Mutex<Option<Listing>> = Mutex::new(None);
static LISTING_REQUESTED: AtomicBool = AtomicBool::new(false);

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

pub(super) fn about() -> Option<AboutView> {
    PLUGINS
        .lock()
        .as_ref()
        .and_then(|listing| listing.about.clone())
}

pub fn learn_about(about: AboutView) -> bool {
    let mut cached = PLUGINS.lock();

    let Some(listing) = cached.as_mut() else {
        return false;
    };
    let changed = listing.about.as_ref() != Some(&about);

    listing.about = Some(about);

    changed
}

pub fn show_automatic_updates(enabled: bool) {
    if let Some(update) = PLUGINS
        .lock()
        .as_mut()
        .and_then(|listing| listing.about.as_mut())
        .and_then(|about| about.update.as_mut())
    {
        update.automatic = enabled;
    }
}

pub(super) fn plugins() -> Vec<PluginView> {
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

pub(super) fn set_enabled(index: usize, enabled: bool) {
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

pub(super) fn send_value(plugin: &str, key: &str, value: Value) {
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

pub(super) fn set_inject(enabled: bool) {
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
