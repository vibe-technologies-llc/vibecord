use std::collections::{BTreeMap, HashSet};

use http::Method;
use serde_json::{Map, Value, json};
use vibecord_plugin_api::{
    Dispatch, DispatchFlow, Effect, HookContext, Notice, Plugin, PluginMeta, PluginSettings,
    RequestFlow, RequestHead, RestRequest, SettingKind, SettingSpec, Snowflake,
};

const SNAPSHOT_VERSION: u64 = 1;
const TITLE: &str = "Discord";
const MAX_OFFLINE_NOTICES: usize = 10;
const FRIEND: u64 = 1;
const INCOMING_REQUEST: u64 = 3;
const OUTGOING_REQUEST: u64 = 4;
const GROUP_DM: u64 = 3;

const FRIENDS: &str = "friends";
const REQUESTS: &str = "friend_requests";
const GUILDS: &str = "guilds";
const GROUPS: &str = "groups";
const OFFLINE: &str = "while_closed";

const WATCHED: &[&str] = &[
    "READY",
    "RELATIONSHIP_ADD",
    "RELATIONSHIP_UPDATE",
    "RELATIONSHIP_REMOVE",
    "GUILD_CREATE",
    "GUILD_UPDATE",
    "GUILD_DELETE",
    "CHANNEL_CREATE",
    "CHANNEL_UPDATE",
    "CHANNEL_DELETE",
    "CHANNEL_RECIPIENT_REMOVE",
];

static META: PluginMeta = PluginMeta {
    id: "relationship-notifier",
    name: "Relationship Notifier",
    description: "Shows a desktop notification when a friend removes you, a friend request is cancelled, or you are removed from a server or group, including while Discord was closed.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    settings: &[
        SettingSpec {
            key: FRIENDS,
            description: "Tell when a friend removes you.",
            kind: SettingKind::Bool { default: true },
        },
        SettingSpec {
            key: REQUESTS,
            description: "Tell when a friend request to or from you is cancelled.",
            kind: SettingKind::Bool { default: true },
        },
        SettingSpec {
            key: GUILDS,
            description: "Tell when you are removed from a server.",
            kind: SettingKind::Bool { default: true },
        },
        SettingSpec {
            key: GROUPS,
            description: "Tell when you are removed from a group DM.",
            kind: SettingKind::Bool { default: true },
        },
        SettingSpec {
            key: OFFLINE,
            description: "At login, tell what changed while Discord was closed.",
            kind: SettingKind::Bool { default: true },
        },
    ],
    message_commands: &[],
    chat_commands: &[],
};

#[derive(Clone, Debug, Default, PartialEq)]
struct Account {
    relationships: BTreeMap<Snowflake, (u64, String)>,
    guilds: BTreeMap<Snowflake, String>,
    groups: BTreeMap<Snowflake, String>,
}

impl Account {
    fn friends(&self) -> impl Iterator<Item = (&Snowflake, &String)> {
        self.relationships
            .iter()
            .filter(|(_, (kind, _))| *kind == FRIEND)
            .map(|(id, (_, name))| (id, name))
    }

    fn to_json(&self) -> Value {
        let names = |map: &BTreeMap<Snowflake, String>| -> Map<String, Value> {
            map.iter()
                .map(|(id, name)| (id.to_string(), Value::String(name.clone())))
                .collect()
        };

        json!({
            "friends": names(&self.friends().map(|(id, name)| (*id, name.clone())).collect()),
            "guilds": names(&self.guilds),
            "groups": names(&self.groups),
        })
    }

    fn from_json(value: &Value) -> Self {
        let names = |key: &str| -> BTreeMap<Snowflake, String> {
            value
                .get(key)
                .and_then(Value::as_object)
                .into_iter()
                .flatten()
                .filter_map(|(id, name)| Some((id.parse().ok()?, name.as_str()?.to_owned())))
                .collect()
        };

        Self {
            relationships: names("friends")
                .into_iter()
                .map(|(id, name)| (id, (FRIEND, name)))
                .collect(),
            guilds: names("guilds"),
            groups: names("groups"),
        }
    }
}

#[derive(Clone, Copy)]
struct Choices {
    friends: bool,
    requests: bool,
    guilds: bool,
    groups: bool,
    offline: bool,
}

pub struct RelationshipNotifier {
    choices: Choices,
    account: Option<Snowflake>,
    current: Account,
    saved: BTreeMap<Snowflake, Account>,
    left_by_me: HashSet<Snowflake>,
    pending: Vec<Effect>,
}

impl Default for RelationshipNotifier {
    fn default() -> Self {
        Self {
            choices: Choices {
                friends: true,
                requests: true,
                guilds: true,
                groups: true,
                offline: true,
            },
            account: None,
            current: Account::default(),
            saved: BTreeMap::new(),
            left_by_me: HashSet::new(),
            pending: Vec::new(),
        }
    }
}

fn user_name(user: &Value) -> Option<String> {
    ["global_name", "username"]
        .iter()
        .find_map(|key| user.get(*key).and_then(Value::as_str))
        .map(str::to_owned)
}

fn guild_name(guild: &Value) -> Option<String> {
    guild
        .get("name")
        .or_else(|| guild.pointer("/properties/name"))
        .and_then(Value::as_str)
        .map(str::to_owned)
}

fn group_name(channel: &Value, users: &[Value]) -> String {
    if let Some(name) = channel
        .get("name")
        .and_then(Value::as_str)
        .filter(|name| !name.is_empty())
    {
        return name.to_owned();
    }

    let mut members: Vec<String> = channel
        .get("recipients")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(user_name)
        .collect();

    if members.is_empty() {
        members = channel
            .get("recipient_ids")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Snowflake::from_json)
            .filter_map(|id| {
                users
                    .iter()
                    .find(|user| Snowflake::field(user, "id") == Some(id))
                    .and_then(user_name)
            })
            .collect();
    }

    if members.is_empty() {
        "a group DM".to_owned()
    } else {
        format!("the group with {}", members.join(", "))
    }
}

fn is_member(guild: &Value) -> bool {
    guild
        .get("joined_at")
        .is_some_and(|joined| !joined.is_null())
}

fn is_group(channel: &Value) -> bool {
    channel.get("type").and_then(Value::as_u64) == Some(GROUP_DM)
}

fn array<'a>(value: &'a Value, key: &str) -> impl Iterator<Item = &'a Value> {
    value
        .get(key)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
}

impl RelationshipNotifier {
    fn notify(&mut self, body: String) {
        self.pending.push(Effect::Notify(Notice::new(TITLE, body)));
    }

    fn save(&mut self) {
        let Some(account) = self.account else {
            return;
        };

        self.saved.insert(account, self.current.clone());

        let accounts: Map<String, Value> = self
            .saved
            .iter()
            .map(|(id, account)| (id.to_string(), account.to_json()))
            .collect();

        self.pending.push(Effect::Save(json!({
            "version": SNAPSHOT_VERSION,
            "accounts": accounts,
        })));
    }

    fn relationship_entry(
        relationship: &Value,
        users: &[Value],
    ) -> Option<(Snowflake, u64, String)> {
        let id = Snowflake::field(relationship, "id")
            .or_else(|| Snowflake::field(relationship, "user_id"))?;
        let kind = relationship.get("type").and_then(Value::as_u64)?;
        let name = relationship
            .get("user")
            .and_then(user_name)
            .or_else(|| {
                users
                    .iter()
                    .find(|user| Snowflake::field(user, "id") == Some(id))
                    .and_then(user_name)
            })
            .or_else(|| {
                relationship
                    .get("nickname")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            })
            .unwrap_or_else(|| format!("user {id}"));

        Some((id, kind, name))
    }

    fn observe_ready(&mut self, account: Option<Snowflake>, data: &Value) {
        let users: Vec<Value> = array(data, "users").cloned().collect();
        let mut fresh = Account::default();

        for relationship in array(data, "relationships") {
            if let Some((id, kind, name)) = Self::relationship_entry(relationship, &users) {
                fresh.relationships.insert(id, (kind, name));
            }
        }

        for guild in array(data, "guilds") {
            let Some(id) = Snowflake::field(guild, "id") else {
                continue;
            };
            let known = self
                .saved
                .get(&account.unwrap_or(Snowflake(0)))
                .and_then(|saved| saved.guilds.get(&id).cloned());
            let name = guild_name(guild)
                .or(known)
                .unwrap_or_else(|| format!("server {id}"));

            fresh.guilds.insert(id, name);
        }

        if let Some(saved) = account.and_then(|account| self.saved.get(&account)) {
            fresh.groups = saved.groups.clone();
        }

        for channel in array(data, "private_channels").filter(|channel| is_group(channel)) {
            if let Some(id) = Snowflake::field(channel, "id") {
                fresh.groups.insert(id, group_name(channel, &users));
            }
        }

        if self.choices.offline
            && let Some(account) = account
            && let Some(before) = self.saved.get(&account).cloned()
        {
            self.report_offline(&before, &fresh, data);
        }

        self.account = account;
        self.current = fresh;
        self.left_by_me.clear();
        self.save();
    }

    fn report_offline(&mut self, before: &Account, after: &Account, ready: &Value) {
        let listed = |key: &str| ready.get(key).and_then(Value::as_array).is_some();
        let mut lines = Vec::new();

        if self.choices.friends && listed("relationships") {
            let friends_now: HashSet<&Snowflake> = after.friends().map(|(id, _)| id).collect();

            lines.extend(
                before
                    .friends()
                    .filter(|(id, _)| !friends_now.contains(id))
                    .map(|(_, name)| format!("{name} is no longer your friend.")),
            );
        }

        if self.choices.guilds && listed("guilds") && !after.guilds.is_empty() {
            lines.extend(
                before
                    .guilds
                    .iter()
                    .filter(|(id, _)| !after.guilds.contains_key(id))
                    .map(|(_, name)| format!("You are no longer in {name}.")),
            );
        }

        let extra = lines.len().saturating_sub(MAX_OFFLINE_NOTICES);

        for line in lines.into_iter().take(MAX_OFFLINE_NOTICES) {
            self.notify(format!("While Discord was closed: {line}"));
        }

        if extra > 0 {
            self.notify(format!("While Discord was closed: {extra} more changes."));
        }
    }

    fn relationship_removed(&mut self, data: &Value) {
        let Some(id) = Snowflake::field(data, "id") else {
            return;
        };
        let known = self.current.relationships.remove(&id);
        let by_me = self.left_by_me.remove(&id);
        let kind = known
            .as_ref()
            .map(|(kind, _)| *kind)
            .or_else(|| data.get("type").and_then(Value::as_u64));
        let name = known
            .map(|(_, name)| name)
            .unwrap_or_else(|| format!("user {id}"));

        if !by_me {
            match kind {
                Some(FRIEND) if self.choices.friends => {
                    self.notify(format!("{name} removed you as a friend."));
                }
                Some(INCOMING_REQUEST) if self.choices.requests => {
                    self.notify(format!("{name} cancelled their friend request."));
                }
                Some(OUTGOING_REQUEST) if self.choices.requests => {
                    self.notify(format!("{name} declined your friend request."));
                }
                _ => {}
            }
        }

        self.save();
    }

    fn guild_removed(&mut self, data: &Value) {
        if data.get("unavailable").and_then(Value::as_bool) == Some(true) {
            return;
        }

        let Some(id) = Snowflake::field(data, "id") else {
            return;
        };
        let name = self.current.guilds.remove(&id);

        if !self.left_by_me.remove(&id)
            && self.choices.guilds
            && let Some(name) = name
        {
            self.notify(format!("You are no longer in {name}."));
        }

        self.save();
    }

    fn group_removed(&mut self, id: Snowflake) {
        let Some(name) = self.current.groups.remove(&id) else {
            return;
        };

        if !self.left_by_me.remove(&id) && self.choices.groups {
            self.notify(format!("You were removed from {name}."));
        }

        self.save();
    }
}

fn left_target(head: &RequestHead) -> Option<Snowflake> {
    let segments = head.route_segments()?;

    if head.method != Method::DELETE {
        return None;
    }

    match segments.as_slice() {
        ["users", "@me", "relationships", id]
        | ["users", "@me", "guilds", id]
        | ["channels", id] => id.parse().ok(),
        _ => None,
    }
}

impl Plugin for RelationshipNotifier {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn configure(&mut self, settings: &PluginSettings) {
        self.choices = Choices {
            friends: settings.bool(FRIENDS),
            requests: settings.bool(REQUESTS),
            guilds: settings.bool(GUILDS),
            groups: settings.bool(GROUPS),
            offline: settings.bool(OFFLINE),
        };
    }

    fn restore(&mut self, saved: &Value) {
        if saved.get("version").and_then(Value::as_u64) != Some(SNAPSHOT_VERSION) {
            return;
        }

        self.saved = saved
            .get("accounts")
            .and_then(Value::as_object)
            .into_iter()
            .flatten()
            .filter_map(|(id, account)| Some((id.parse().ok()?, Account::from_json(account))))
            .collect();
    }

    fn take_effects(&mut self) -> Vec<Effect> {
        std::mem::take(&mut self.pending)
    }

    fn wants_request(&self, head: &RequestHead) -> bool {
        left_target(head).is_some()
    }

    fn on_request(&mut self, _context: HookContext<'_>, request: &mut RestRequest) -> RequestFlow {
        if let Some(id) = left_target(&request.head) {
            self.left_by_me.insert(id);
        }

        RequestFlow::Forward
    }

    fn wants_dispatch(&self, name: &str) -> bool {
        WATCHED.contains(&name)
    }

    fn on_dispatch(&mut self, context: HookContext<'_>, event: &mut Dispatch) -> DispatchFlow {
        let data = &event.data;

        match event.name.as_str() {
            "READY" => self.observe_ready(context.session.user_id, data),
            "RELATIONSHIP_ADD" | "RELATIONSHIP_UPDATE" => {
                if let Some((id, kind, name)) = Self::relationship_entry(data, &[]) {
                    let name = match self.current.relationships.get(&id) {
                        Some((_, known)) if data.get("user").is_none() => known.clone(),
                        _ => name,
                    };
                    let changed = self.current.relationships.insert(id, (kind, name.clone()))
                        != Some((kind, name));

                    if changed {
                        self.save();
                    }
                }
            }
            "RELATIONSHIP_REMOVE" => self.relationship_removed(data),
            "GUILD_CREATE" | "GUILD_UPDATE" => {
                if let (Some(id), Some(name)) = (Snowflake::field(data, "id"), guild_name(data))
                    && (is_member(data) || self.current.guilds.contains_key(&id))
                    && self.current.guilds.insert(id, name.clone()).as_ref() != Some(&name)
                {
                    self.save();
                }
            }
            "GUILD_DELETE" => self.guild_removed(data),
            "CHANNEL_CREATE" | "CHANNEL_UPDATE" if is_group(data) => {
                if let Some(id) = Snowflake::field(data, "id") {
                    let name = group_name(data, &[]);

                    if self.current.groups.insert(id, name.clone()).as_ref() != Some(&name) {
                        self.save();
                    }
                }
            }
            "CHANNEL_DELETE" if is_group(data) => {
                if let Some(id) = Snowflake::field(data, "id") {
                    self.group_removed(id);
                }
            }
            "CHANNEL_RECIPIENT_REMOVE" => {
                let removed = data.pointer("/user/id").and_then(Snowflake::from_json);

                if removed.is_some_and(|user| context.session.is_self(user))
                    && let Some(id) = Snowflake::field(data, "channel_id")
                {
                    self.group_removed(id);
                }
            }
            _ => {}
        }

        DispatchFlow::Forward
    }
}

#[cfg(test)]
mod tests {
    use vibecord_plugin_api::Session;

    use super::*;
    use crate::testing::{configured, context};

    fn session() -> Session {
        Session {
            user_id: Some(Snowflake(1)),
            ..Session::default()
        }
    }

    fn ready() -> Value {
        json!({
            "user": { "id": "1" },
            "users": [{ "id": "20", "username": "bob" }],
            "relationships": [
                { "id": "10", "type": 1, "user": { "id": "10", "username": "alice", "global_name": "Alice" } },
                { "user_id": "20", "type": 1 },
                { "id": "30", "type": 3, "user": { "id": "30", "username": "carol" } },
                { "id": "40", "type": 4, "user": { "id": "40", "username": "dave" } },
            ],
            "guilds": [
                { "id": "100", "name": "Rustaceans" },
                { "id": "101", "properties": { "name": "Gamers" } },
            ],
            "private_channels": [
                { "id": "200", "type": 3, "name": "Trip" },
                { "id": "201", "type": 1, "recipient_ids": ["10"] },
            ],
        })
    }

    fn dispatch(plugin: &mut RelationshipNotifier, name: &str, data: Value) -> Vec<Effect> {
        let session = session();
        let mut event = Dispatch::new(name, Some(1), data);

        plugin.on_dispatch(context(&session), &mut event);
        plugin.take_effects()
    }

    fn notices(effects: &[Effect]) -> Vec<&str> {
        effects
            .iter()
            .filter_map(|effect| match effect {
                Effect::Notify(notice) => Some(notice.body.as_str()),
                Effect::Save(_) | Effect::Fetch(_) | Effect::Gateway(_) | Effect::Timer { .. } => {
                    None
                }
            })
            .collect()
    }

    fn snapshot(effects: &[Effect]) -> Value {
        effects
            .iter()
            .rev()
            .find_map(|effect| match effect {
                Effect::Save(state) => Some(state.clone()),
                Effect::Notify(_)
                | Effect::Fetch(_)
                | Effect::Gateway(_)
                | Effect::Timer { .. } => None,
            })
            .unwrap()
    }

    fn running() -> RelationshipNotifier {
        let mut plugin = configured(RelationshipNotifier::default(), json!({}));

        dispatch(&mut plugin, "READY", ready());
        plugin
    }

    #[test]
    fn ready_is_saved_per_account() {
        let mut plugin = configured(RelationshipNotifier::default(), json!({}));

        let effects = dispatch(&mut plugin, "READY", ready());

        assert!(notices(&effects).is_empty());
        assert_eq!(
            snapshot(&effects),
            json!({
                "version": 1,
                "accounts": { "1": {
                    "friends": { "10": "Alice", "20": "bob" },
                    "guilds": { "100": "Rustaceans", "101": "Gamers" },
                    "groups": { "200": "Trip" },
                } },
            })
        );
    }

    #[test]
    fn removals_by_others_are_told_and_mine_are_not() {
        let mut plugin = running();

        let unfriended = dispatch(
            &mut plugin,
            "RELATIONSHIP_REMOVE",
            json!({ "id": "10", "type": 1 }),
        );
        let cancelled = dispatch(
            &mut plugin,
            "RELATIONSHIP_REMOVE",
            json!({ "id": "30", "type": 3 }),
        );
        let declined = dispatch(
            &mut plugin,
            "RELATIONSHIP_REMOVE",
            json!({ "id": "40", "type": 4 }),
        );
        let kicked = dispatch(&mut plugin, "GUILD_DELETE", json!({ "id": "100" }));
        let outage = dispatch(
            &mut plugin,
            "GUILD_DELETE",
            json!({ "id": "101", "unavailable": true }),
        );
        let removed = dispatch(
            &mut plugin,
            "CHANNEL_RECIPIENT_REMOVE",
            json!({ "channel_id": "200", "user": { "id": "1" } }),
        );

        assert_eq!(notices(&unfriended), vec!["Alice removed you as a friend."]);
        assert_eq!(
            notices(&cancelled),
            vec!["carol cancelled their friend request."]
        );
        assert_eq!(
            notices(&declined),
            vec!["dave declined your friend request."]
        );
        assert_eq!(notices(&kicked), vec!["You are no longer in Rustaceans."]);
        assert!(outage.is_empty());
        assert_eq!(notices(&removed), vec!["You were removed from Trip."]);

        let session = session();
        let mut leave = RestRequest {
            head: crate::testing::head(Method::DELETE, "/api/v9/users/@me/relationships/20"),
            body: None,
        };

        assert!(plugin.wants_request(&leave.head));

        plugin.on_request(context(&session), &mut leave);

        let mine = dispatch(
            &mut plugin,
            "RELATIONSHIP_REMOVE",
            json!({ "id": "20", "type": 1 }),
        );

        assert!(notices(&mine).is_empty());
        assert_eq!(snapshot(&mine)["accounts"]["1"]["friends"], json!({}));
    }

    #[test]
    fn changes_while_closed_are_told_at_login() {
        let mut first = running();

        let saved = snapshot(&dispatch(
            &mut first,
            "GUILD_CREATE",
            json!({ "id": "102", "name": "New", "joined_at": "2026-12-01T00:00:00+00:00" }),
        ));
        let mut plugin = configured(RelationshipNotifier::default(), json!({}));
        let mut later = ready();

        later["relationships"].as_array_mut().unwrap().remove(0);
        later["guilds"].as_array_mut().unwrap().remove(1);
        later["private_channels"] = json!([]);

        plugin.restore(&saved);

        let effects = dispatch(&mut plugin, "READY", later);

        assert_eq!(
            notices(&effects),
            vec![
                "While Discord was closed: Alice is no longer your friend.",
                "While Discord was closed: You are no longer in Gamers.",
                "While Discord was closed: You are no longer in New.",
            ]
        );
    }

    #[test]
    fn a_ready_listing_some_group_dms_forgets_none() {
        let mut first = running();

        let saved = snapshot(&dispatch(
            &mut first,
            "CHANNEL_CREATE",
            json!({ "id": "202", "type": 3, "name": "Band" }),
        ));
        let mut plugin = configured(RelationshipNotifier::default(), json!({}));
        let mut later = ready();

        later["private_channels"] = json!([{ "id": "203", "type": 3, "name": "Club" }]);

        plugin.restore(&saved);

        let effects = dispatch(&mut plugin, "READY", later);
        let left = dispatch(
            &mut plugin,
            "CHANNEL_DELETE",
            json!({ "id": "202", "type": 3 }),
        );

        assert!(notices(&effects).is_empty());
        assert_eq!(
            snapshot(&effects)["accounts"]["1"]["groups"],
            json!({ "200": "Trip", "202": "Band", "203": "Club" })
        );
        assert_eq!(notices(&left), vec!["You were removed from Band."]);
    }

    #[test]
    fn a_previewed_server_is_not_membership() {
        let mut plugin = running();

        let previewed = dispatch(
            &mut plugin,
            "GUILD_CREATE",
            json!({ "id": "104", "name": "Lurked", "joined_at": null }),
        );
        let updated = dispatch(
            &mut plugin,
            "GUILD_UPDATE",
            json!({ "id": "104", "name": "Lurked Again" }),
        );
        let closed = dispatch(&mut plugin, "GUILD_DELETE", json!({ "id": "104" }));
        let renamed = dispatch(
            &mut plugin,
            "GUILD_UPDATE",
            json!({ "id": "100", "name": "Crabs" }),
        );
        let kicked = dispatch(&mut plugin, "GUILD_DELETE", json!({ "id": "100" }));

        assert!(previewed.is_empty());
        assert!(updated.is_empty());
        assert!(notices(&closed).is_empty());
        assert!(notices(&renamed).is_empty() && !renamed.is_empty());
        assert_eq!(notices(&kicked), vec!["You are no longer in Crabs."]);
    }

    #[test]
    fn settings_silence_each_kind() {
        let mut plugin = configured(
            RelationshipNotifier::default(),
            json!({ "friends": false, "guilds": false, "while_closed": false }),
        );

        dispatch(&mut plugin, "READY", ready());

        assert!(
            notices(&dispatch(
                &mut plugin,
                "RELATIONSHIP_REMOVE",
                json!({ "id": "10" })
            ))
            .is_empty()
        );
        assert!(
            notices(&dispatch(
                &mut plugin,
                "GUILD_DELETE",
                json!({ "id": "100" })
            ))
            .is_empty()
        );

        let saved = snapshot(&dispatch(
            &mut plugin,
            "GUILD_CREATE",
            json!({ "id": "103", "name": "X", "joined_at": "2026-12-01T00:00:00+00:00" }),
        ));

        plugin.restore(&saved);

        assert!(notices(&dispatch(&mut plugin, "READY", json!({ "guilds": [] }))).is_empty());
        assert!(!plugin.wants_request(&crate::testing::head(Method::GET, "/api/v9/channels/5")));
    }
}
