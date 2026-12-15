use http::Method;
use serde_json::Value;
use vibecord_plugin_api::{
    Effect, Fetch, HookContext, Plugin, PluginSettings, RequestHead, RestRequest, Session,
    Timestamp,
};

pub const NOW: Timestamp = Timestamp::from_unix_millis(1_765_400_000_000);

pub fn head(method: Method, path: &str) -> RequestHead {
    RequestHead {
        method,
        host: "discord.com".into(),
        path: path.into(),
        query: None,
    }
}

pub fn request(method: Method, path: &str, body: Value) -> RestRequest {
    RestRequest {
        head: head(method, path),
        body: Some(body),
    }
}

pub fn context(session: &Session) -> HookContext<'_> {
    HookContext { session, now: NOW }
}

pub fn configured<P: Plugin>(mut plugin: P, overrides: Value) -> P {
    reconfigure(&mut plugin, overrides);

    plugin
}

pub fn reconfigure(plugin: &mut impl Plugin, overrides: Value) {
    let raw = overrides.as_object().cloned().unwrap_or_default();
    let settings = PluginSettings::resolve(plugin.meta().settings, &raw).unwrap();

    plugin.configure(&settings);
}

pub fn fetches(plugin: &mut impl Plugin) -> Vec<Fetch> {
    plugin
        .take_effects()
        .into_iter()
        .flat_map(|effect| match effect {
            Effect::Fetch(fetches) => fetches,
            _ => Vec::new(),
        })
        .collect()
}

pub fn saved(plugin: &mut impl Plugin) -> Option<Value> {
    plugin
        .take_effects()
        .into_iter()
        .rev()
        .find_map(|effect| match effect {
            Effect::Save(document) => Some(document),
            _ => None,
        })
}
