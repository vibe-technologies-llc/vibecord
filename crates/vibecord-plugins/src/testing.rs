use http::Method;
use serde_json::Value;
use vibecord_plugin_api::{
    Effect, Fetch, FetchResponse, Fetched, GatewayCommand, HookContext, Notice, Plugin,
    PluginSettings, RequestHead, RestRequest, Session, SocketRequest, SteamStatus, Timestamp,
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

#[derive(Debug, Default)]
pub struct Queued {
    pub count: usize,
    pub fetches: Vec<Fetch>,
    pub notices: Vec<Notice>,
    pub saves: Vec<Value>,
    pub gateway: Vec<GatewayCommand>,
    pub timers: Vec<u64>,
    pub sockets: Vec<SocketRequest>,
    pub turn_offs: usize,
    pub steam_statuses: Vec<SteamStatus>,
}

impl Queued {
    pub fn of(effects: impl IntoIterator<Item = Effect>) -> Self {
        let mut queued = Self::default();

        for effect in effects {
            queued.count += 1;

            match effect {
                Effect::Fetch(fetches) => queued.fetches.extend(fetches),
                Effect::Notify(notice) => queued.notices.push(notice),
                Effect::Save(document) => queued.saves.push(document),
                Effect::Gateway(command) => queued.gateway.push(command),
                Effect::Timer { after_millis } => queued.timers.push(after_millis),
                Effect::Socket(request) => queued.sockets.push(request),
                Effect::TurnOff => queued.turn_offs += 1,
                Effect::SteamStatus(status) => queued.steam_statuses.push(status),
            }
        }

        queued
    }

    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    pub fn notice_bodies(&self) -> Vec<&str> {
        self.notices
            .iter()
            .map(|notice| notice.body.as_str())
            .collect()
    }
}

pub fn queued(plugin: &mut impl Plugin) -> Queued {
    Queued::of(plugin.take_effects())
}

pub fn fetches(plugin: &mut impl Plugin) -> Vec<Fetch> {
    queued(plugin).fetches
}

pub fn fetched(fetch: Fetch, status: u16) -> Fetched {
    Fetched {
        fetch,
        result: Ok(FetchResponse {
            status,
            content_type: None,
            body: Vec::new(),
        }),
    }
}

pub fn saved(plugin: &mut impl Plugin) -> Option<Value> {
    queued(plugin).saves.pop()
}

pub fn notices(plugin: &mut impl Plugin) -> Vec<Notice> {
    queued(plugin).notices
}

pub fn gateway(plugin: &mut impl Plugin) -> Vec<GatewayCommand> {
    queued(plugin).gateway
}

pub fn timers(plugin: &mut impl Plugin) -> Vec<u64> {
    queued(plugin).timers
}

pub fn steam_statuses(plugin: &mut impl Plugin) -> Vec<SteamStatus> {
    queued(plugin).steam_statuses
}
