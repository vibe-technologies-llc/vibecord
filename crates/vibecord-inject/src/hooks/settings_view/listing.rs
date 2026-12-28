use std::sync::Arc;

use serde_json::Value;
use vibecord_control::PluginView;

use super::{
    super::{page_model::listed, plugin_switches},
    QUERY,
};

pub fn search_lists_vibecord() -> bool {
    let query = QUERY.lock().clone();

    query.trim().is_empty()
        || plugin_switches::plugins().is_none_or(|plugins| !listed(&plugins, &query).is_empty())
}

pub(super) fn plugins_arrived() -> bool {
    plugins().is_some()
}

pub(super) fn plugins() -> Option<Arc<Vec<PluginView>>> {
    plugin_switches::plugins()
}

pub(super) fn set_enabled(index: usize, enabled: bool) {
    if let Some(plugin) = plugins().as_ref().and_then(|plugins| plugins.get(index)) {
        plugin_switches::set_enabled(&plugin.id, enabled);
    }
}

pub(super) fn send_value(plugin: &str, key: &str, value: Value) {
    plugin_switches::set_value(plugin, key, value);
}
