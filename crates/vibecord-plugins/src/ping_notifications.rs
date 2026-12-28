use std::{
    collections::{HashMap, HashSet},
    mem,
};

use serde_json::Value;
use vibecord_plugin_api::{
    Dispatch, DispatchFlow, Effect, GatewayCommand, HookContext, Opcode, Plugin, PluginMeta,
    PluginSettings, SendFlow, SettingSpec, Snowflake,
};

use crate::{
    message_notice::{self, Incoming, Names},
    own_status::OwnStatus,
    pings,
};

const FRIENDS: &str = "friends";
const MENTIONS: &str = "mentions";
const DIRECT_MESSAGES: &str = "direct_messages";
const CREATE: &str = "MESSAGE_CREATE";
const FRIEND: u64 = 1;

const WATCHED: &[&str] = &[
    CREATE,
    "RELATIONSHIP_ADD",
    "RELATIONSHIP_UPDATE",
    "RELATIONSHIP_REMOVE",
    "GUILD_MEMBER_UPDATE",
];

static META: PluginMeta = PluginMeta {
    id: "ping-notifications",
    name: "Ping Notifications",
    description: "Shows a desktop notification for friends' messages, mentions and direct \
                  messages, except in Do Not Disturb. Discord's own notifications still fire; \
                  turn them off to avoid getting two.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[],
    chat_commands: &[],
    settings: &[
        SettingSpec::bool(FRIENDS, "Notify for every message from a friend.", true),
        SettingSpec::bool(
            MENTIONS,
            "Notify when you, one of your roles or everyone is mentioned.",
            true,
        ),
        SettingSpec::bool(DIRECT_MESSAGES, "Notify for every direct message.", true),
    ],
};

#[derive(Default)]
pub struct PingNotifications {
    friends: bool,
    mentions: bool,
    direct_messages: bool,
    friend_ids: HashSet<Snowflake>,
    own_roles: HashMap<Snowflake, Vec<Snowflake>>,
    status: OwnStatus,
    names: Names,
    effects: Vec<Effect>,
}

fn items<'a>(value: &'a Value, key: &str) -> impl Iterator<Item = &'a Value> {
    value
        .get(key)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
}

fn roles(member: &Value) -> Vec<Snowflake> {
    items(member, "roles")
        .filter_map(Snowflake::from_json)
        .collect()
}

fn member_id(member: &Value) -> Option<Snowflake> {
    Snowflake::field(member, "user_id").or_else(|| Snowflake::field(member.get("user")?, "id"))
}

impl PingNotifications {
    fn learn_member(&mut self, own: Snowflake, guild: Option<Snowflake>, member: &Value) {
        if let Some(guild) = guild
            && member_id(member) == Some(own)
        {
            self.own_roles.insert(guild, roles(member));
        }
    }

    fn learn_guild(&mut self, own: Snowflake, guild: &Value) {
        let id = Snowflake::field(guild, "id");

        for member in items(guild, "members") {
            self.learn_member(own, id, member);
        }
    }

    fn learn_relationship(&mut self, relationship: &Value) {
        let Some(user) = Snowflake::field(relationship, "id")
            .or_else(|| Snowflake::field(relationship, "user_id"))
        else {
            return;
        };

        if relationship.get("type").and_then(Value::as_u64) == Some(FRIEND) {
            self.friend_ids.insert(user);
        } else {
            self.friend_ids.remove(&user);
        }
    }

    fn observe(&mut self, own: Option<Snowflake>, event: &Dispatch) {
        let data = &event.data;

        match event.name.as_str() {
            "READY" => {
                self.friend_ids.clear();
                self.own_roles.clear();

                for relationship in items(data, "relationships") {
                    self.learn_relationship(relationship);
                }

                let Some(own) = own else {
                    return;
                };

                for (index, guild) in items(data, "guilds").enumerate() {
                    self.learn_guild(own, guild);

                    let merged = data
                        .get("merged_members")
                        .and_then(|members| members.get(index))
                        .and_then(Value::as_array);

                    for member in merged.into_iter().flatten() {
                        self.learn_member(own, Snowflake::field(guild, "id"), member);
                    }
                }
            }

            "GUILD_CREATE" => {
                if let Some(own) = own {
                    self.learn_guild(own, data);
                }
            }

            "GUILD_MEMBER_UPDATE" => {
                if let Some(own) = own {
                    self.learn_member(own, Snowflake::field(data, "guild_id"), data);
                }
            }

            "RELATIONSHIP_ADD" | "RELATIONSHIP_UPDATE" => self.learn_relationship(data),

            "RELATIONSHIP_REMOVE" => {
                if let Some(user) = Snowflake::field(data, "id") {
                    self.friend_ids.remove(&user);
                }
            }

            _ => {}
        }
    }

    fn pings(&self, own: Option<Snowflake>, incoming: &Incoming<'_>) -> bool {
        let mentioned = || {
            let roles = incoming
                .guild
                .and_then(|guild| self.own_roles.get(&guild))
                .map_or(&[][..], Vec::as_slice);

            pings::mentions_everyone(incoming.message)
                || pings::mentions_role(incoming.message, roles)
                || own.is_some_and(|own| pings::mentions_user(incoming.message, own))
        };

        (self.friends && self.friend_ids.contains(&incoming.author))
            || (self.direct_messages && incoming.guild.is_none())
            || (self.mentions && mentioned())
    }
}

impl Plugin for PingNotifications {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn configure(&mut self, settings: &PluginSettings) {
        self.friends = settings.bool(FRIENDS);
        self.mentions = settings.bool(MENTIONS);
        self.direct_messages = settings.bool(DIRECT_MESSAGES);
    }

    fn take_effects(&mut self) -> Vec<Effect> {
        mem::take(&mut self.effects)
    }

    fn wants_command(&self, op: Opcode) -> bool {
        OwnStatus::wants_command(op)
    }

    fn on_command(&mut self, _context: HookContext<'_>, command: &mut GatewayCommand) -> SendFlow {
        self.status.command(command);

        SendFlow::Forward
    }

    fn wants_dispatch(&self, name: &str) -> bool {
        OwnStatus::wants_dispatch(name)
            || WATCHED.contains(&name)
            || message_notice::NAME_EVENTS.contains(&name)
    }

    fn on_dispatch(&mut self, context: HookContext<'_>, event: &mut Dispatch) -> DispatchFlow {
        let own = context.session.user_id;

        self.status.dispatch(context.session, event);
        self.names.observe(event);
        self.observe(own, event);

        if event.is(CREATE)
            && !self.status.is_dnd()
            && let Some(incoming) = message_notice::incoming(context.session, &event.data)
            && self.pings(own, &incoming)
        {
            self.effects
                .push(Effect::Notify(incoming.notice(&self.names)));
        }

        DispatchFlow::Forward
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use vibecord_plugin_api::Session;

    use super::*;
    use crate::testing::{configured, context, queued};

    fn event(plugin: &mut PingNotifications, name: &str, data: Value) -> usize {
        let session = Session {
            user_id: Some(Snowflake(1)),
            ..Session::default()
        };

        plugin.on_dispatch(context(&session), &mut Dispatch::new(name, None, data));

        queued(plugin).notices.len()
    }

    fn started(overrides: Value) -> PingNotifications {
        let mut plugin = configured(PingNotifications::default(), overrides);

        event(
            &mut plugin,
            "READY",
            json!({
                "relationships": [{ "id": "8", "type": 1 }, { "id": "9", "type": 2 }],
                "guilds": [{ "id": "60" }],
                "merged_members": [[{ "user_id": "1", "roles": ["70"] }]],
            }),
        );

        plugin
    }

    fn from(author: &str, guild: Option<&str>) -> Value {
        let mut message =
            json!({ "channel_id": "50", "author": { "id": author }, "content": "hi" });

        if let Some(guild) = guild {
            message["guild_id"] = json!(guild);
        }

        message
    }

    #[test]
    fn friends_mentions_and_direct_messages_notify() {
        let mut plugin = started(json!({}));
        let mut mention = from("5", Some("60"));
        let mut role = from("5", Some("60"));

        mention["mentions"] = json!([{ "id": "1" }]);
        role["mention_roles"] = json!(["70"]);

        assert_eq!(event(&mut plugin, CREATE, from("5", Some("60"))), 0);
        assert_eq!(event(&mut plugin, CREATE, from("8", Some("60"))), 1);
        assert_eq!(event(&mut plugin, CREATE, from("5", None)), 1);
        assert_eq!(event(&mut plugin, CREATE, mention), 1);
        assert_eq!(event(&mut plugin, CREATE, role), 1);
        assert_eq!(event(&mut plugin, CREATE, from("1", None)), 0);
    }

    #[test]
    fn switches_and_do_not_disturb_silence_it() {
        let mut plugin = started(json!({ "friends": false, "direct_messages": false }));

        assert_eq!(event(&mut plugin, CREATE, from("8", None)), 0);

        let mut plugin = started(json!({}));

        event(
            &mut plugin,
            "SESSIONS_REPLACE",
            json!([{ "session_id": "all", "status": "dnd" }]),
        );

        assert_eq!(event(&mut plugin, CREATE, from("8", None)), 0);

        event(&mut plugin, "RELATIONSHIP_REMOVE", json!({ "id": "8" }));
        event(
            &mut plugin,
            "SESSIONS_REPLACE",
            json!([{ "session_id": "all", "status": "online" }]),
        );

        assert_eq!(event(&mut plugin, CREATE, from("8", Some("60"))), 0);
    }
}
