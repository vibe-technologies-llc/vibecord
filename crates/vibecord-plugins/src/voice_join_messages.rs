use std::{
    collections::{HashMap, HashSet},
    mem,
};

use serde_json::{Value, json};
use vibecord_plugin_api::{
    Dispatch, DispatchFlow, HookContext, Plugin, PluginMeta, PluginSettings, SettingSpec,
    Snowflake, Timestamp,
};

use crate::{
    markdown,
    voice_rooms::{self, Change, VoiceRooms},
};

const JOINS: &str = "joins";
const LEAVES: &str = "leaves";
const MOVES: &str = "moves";
const CREATE: &str = "MESSAGE_CREATE";
const DIRECT_MESSAGE: u64 = 1;
const FRIEND: u64 = 1;
const EPHEMERAL: u64 = 1 << 6;
const SUPPRESS_NOTIFICATIONS: u64 = 1 << 12;

const WATCHED: &[&str] = &[
    CREATE,
    "CHANNEL_CREATE",
    "CHANNEL_DELETE",
    "RELATIONSHIP_ADD",
    "RELATIONSHIP_UPDATE",
    "RELATIONSHIP_REMOVE",
];

static META: PluginMeta = PluginMeta {
    id: "voice-join-messages",
    name: "Voice Join Messages",
    description: "Adds a line only you can see to a friend's open DM when they join, leave or \
                  move between voice channels.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[],
    chat_commands: &[],
    settings: &[
        SettingSpec::bool(JOINS, "Say when a friend joins voice.", true),
        SettingSpec::bool(LEAVES, "Say when a friend leaves voice.", true),
        SettingSpec::bool(MOVES, "Say when a friend moves to another channel.", true),
    ],
};

#[derive(Default)]
pub struct VoiceJoinMessages {
    joins: bool,
    leaves: bool,
    moves: bool,
    rooms: VoiceRooms,
    friends: HashSet<Snowflake>,
    direct_channels: HashMap<Snowflake, Snowflake>,
    users: HashMap<Snowflake, Value>,
    minted: u64,
}

fn items<'a>(value: &'a Value, key: &str) -> impl Iterator<Item = &'a Value> {
    value
        .get(key)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
}

fn recipient(channel: &Value) -> Option<Snowflake> {
    items(channel, "recipient_ids")
        .find_map(Snowflake::from_json)
        .or_else(|| items(channel, "recipients").find_map(|user| Snowflake::field(user, "id")))
}

fn line(change: &Change) -> Option<(&'static str, String)> {
    let before = change.before.as_ref();
    let after = change.after.as_ref();
    let place = |guild: Option<Snowflake>, channel: Snowflake| match guild {
        Some(_) => format!("the voice channel <#{channel}>"),
        None => "a call".to_owned(),
    };

    match (before, after) {
        (None, Some(after)) => Some((
            JOINS,
            format!("joined {}", place(after.guild, after.channel)),
        )),
        (Some(before), None) => Some((
            LEAVES,
            format!("left {}", place(before.guild, before.channel)),
        )),
        (Some(before), Some(after)) if before.channel != after.channel => Some((
            MOVES,
            format!(
                "moved from {} to {}",
                place(before.guild, before.channel),
                place(after.guild, after.channel)
            ),
        )),
        _ => None,
    }
}

impl VoiceJoinMessages {
    fn learn_relationship(&mut self, relationship: &Value) {
        let Some(user) = Snowflake::field(relationship, "id")
            .or_else(|| Snowflake::field(relationship, "user_id"))
        else {
            return;
        };

        if relationship.get("type").and_then(Value::as_u64) == Some(FRIEND) {
            self.friends.insert(user);
        } else {
            self.friends.remove(&user);
        }

        if let Some(known) = relationship.get("user") {
            self.users.insert(user, known.clone());
        }
    }

    fn learn_channel(&mut self, channel: &Value) {
        if channel.get("type").and_then(Value::as_u64) == Some(DIRECT_MESSAGE)
            && let Some(id) = Snowflake::field(channel, "id")
            && let Some(user) = recipient(channel)
        {
            self.direct_channels.insert(user, id);
        }
    }

    fn observe(&mut self, event: &Dispatch) {
        let data = &event.data;

        match event.name.as_str() {
            "READY" => {
                self.friends.clear();
                self.direct_channels.clear();
                self.users.clear();

                for user in items(data, "users") {
                    if let Some(id) = Snowflake::field(user, "id") {
                        self.users.insert(id, user.clone());
                    }
                }

                for relationship in items(data, "relationships") {
                    self.learn_relationship(relationship);
                }

                for channel in items(data, "private_channels") {
                    self.learn_channel(channel);
                }
            }

            "CHANNEL_CREATE" => self.learn_channel(data),

            "CHANNEL_DELETE" => {
                if let Some(id) = Snowflake::field(data, "id") {
                    self.direct_channels.retain(|_, channel| *channel != id);
                }
            }

            CREATE => {
                if data.get("guild_id").is_none()
                    && data.get("channel_type").and_then(Value::as_u64) == Some(DIRECT_MESSAGE)
                    && let Some(author) = data
                        .get("author")
                        .and_then(|author| Snowflake::field(author, "id"))
                    && self.friends.contains(&author)
                    && let Some(channel) = Snowflake::field(data, "channel_id")
                {
                    self.direct_channels.insert(author, channel);
                }
            }

            "RELATIONSHIP_ADD" | "RELATIONSHIP_UPDATE" => self.learn_relationship(data),

            "RELATIONSHIP_REMOVE" => {
                if let Some(user) = Snowflake::field(data, "id") {
                    self.friends.remove(&user);
                }
            }

            _ => {}
        }
    }

    fn author(&self, user: Snowflake, update: &Value) -> Value {
        update
            .pointer("/member/user")
            .or_else(|| self.users.get(&user))
            .cloned()
            .unwrap_or_else(|| json!({ "id": user.json(), "username": "friend" }))
    }

    fn message(&mut self, now: Timestamp, change: &Change, update: &Value) -> Option<Dispatch> {
        let user = change.user;

        if !self.friends.contains(&user) {
            return None;
        }

        let channel = *self.direct_channels.get(&user)?;
        let (setting, text) = line(change)?;

        let wanted = match setting {
            JOINS => self.joins,
            LEAVES => self.leaves,
            _ => self.moves,
        };

        if !wanted {
            return None;
        }

        let timestamp = jiff::Timestamp::from_millisecond(now.unix_millis).ok()?;

        self.minted += 1;

        Some(Dispatch::new(
            CREATE,
            None,
            json!({
                "id": Snowflake::minted(now, self.minted).json(),
                "channel_id": channel.json(),
                "channel_type": DIRECT_MESSAGE,
                "type": 0,
                "author": self.author(user, update),
                "content": markdown::subtext(&text),
                "timestamp": timestamp.to_string(),
                "edited_timestamp": null,
                "flags": EPHEMERAL | SUPPRESS_NOTIFICATIONS,
                "tts": false,
                "pinned": false,
                "mention_everyone": false,
                "mentions": [],
                "mention_roles": [],
                "attachments": [],
                "embeds": [],
                "components": [],
            }),
        ))
    }
}

impl Plugin for VoiceJoinMessages {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn configure(&mut self, settings: &PluginSettings) {
        self.joins = settings.bool(JOINS);
        self.leaves = settings.bool(LEAVES);
        self.moves = settings.bool(MOVES);
    }

    fn wants_dispatch(&self, name: &str) -> bool {
        voice_rooms::WATCHED.contains(&name) || WATCHED.contains(&name)
    }

    fn on_dispatch(&mut self, context: HookContext<'_>, event: &mut Dispatch) -> DispatchFlow {
        self.observe(event);

        let Some(change) = self.rooms.observe(event) else {
            return DispatchFlow::Forward;
        };

        match self.message(context.now, &change, &event.data) {
            Some(local) => {
                let original = mem::replace(event, Dispatch::new(CREATE, None, Value::Null));

                DispatchFlow::Replace(vec![original, local])
            }

            None => DispatchFlow::Forward,
        }
    }
}

#[cfg(test)]
mod tests {
    use vibecord_plugin_api::Session;

    use super::*;
    use crate::testing::{configured, context};

    fn send(plugin: &mut VoiceJoinMessages, name: &str, data: Value) -> Vec<Dispatch> {
        let session = Session::default();
        let mut event = Dispatch::new(name, Some(4), data);

        match plugin.on_dispatch(context(&session), &mut event) {
            DispatchFlow::Replace(events) => events,
            _ => vec![event],
        }
    }

    fn started(overrides: Value) -> VoiceJoinMessages {
        let mut plugin = configured(VoiceJoinMessages::default(), overrides);

        send(
            &mut plugin,
            "READY",
            json!({
                "users": [{ "id": "8", "username": "kim" }],
                "relationships": [{ "id": "8", "type": 1 }, { "id": "9", "type": 1 }],
                "private_channels": [{ "id": "80", "type": 1, "recipient_ids": ["8"] }],
            }),
        );

        plugin
    }

    fn voice(plugin: &mut VoiceJoinMessages, user: &str, channel: Value) -> Vec<Dispatch> {
        send(
            plugin,
            "VOICE_STATE_UPDATE",
            json!({ "user_id": user, "guild_id": "7", "channel_id": channel }),
        )
    }

    fn lines(events: &[Dispatch]) -> Vec<&str> {
        events
            .iter()
            .filter(|event| event.is(CREATE))
            .filter_map(|event| event.data["content"].as_str())
            .collect()
    }

    #[test]
    fn a_friends_voice_changes_show_in_their_dm() {
        let mut plugin = started(json!({}));

        let joined = voice(&mut plugin, "8", json!("100"));
        let muted = voice(&mut plugin, "8", json!("100"));
        let moved = voice(&mut plugin, "8", json!("101"));
        let left = voice(&mut plugin, "8", Value::Null);

        assert_eq!(joined[0].name, "VOICE_STATE_UPDATE");
        assert_eq!(joined[0].seq, Some(4));
        assert_eq!(lines(&joined), ["-# joined the voice channel <#100>"]);
        assert!(lines(&muted).is_empty());
        assert_eq!(
            lines(&moved),
            ["-# moved from the voice channel <#100> to the voice channel <#101>"]
        );
        assert_eq!(lines(&left), ["-# left the voice channel <#101>"]);

        let message = &joined[1].data;

        assert_eq!(message["channel_id"], "80");
        assert_eq!(message["author"]["username"], "kim");
        assert_eq!(message["flags"], EPHEMERAL | SUPPRESS_NOTIFICATIONS);
        assert_ne!(message["id"], moved[1].data["id"]);
    }

    #[test]
    fn strangers_friends_without_a_dm_and_switched_off_kinds_stay_silent() {
        let mut plugin = started(json!({ "leaves": false }));

        assert!(lines(&voice(&mut plugin, "9", json!("100"))).is_empty());
        assert!(lines(&voice(&mut plugin, "5", json!("100"))).is_empty());

        voice(&mut plugin, "8", json!("100"));

        assert!(lines(&voice(&mut plugin, "8", Value::Null)).is_empty());

        send(&mut plugin, "CHANNEL_DELETE", json!({ "id": "80" }));

        assert!(lines(&voice(&mut plugin, "8", json!("100"))).is_empty());

        send(
            &mut plugin,
            "CHANNEL_CREATE",
            json!({ "id": "81", "type": 1, "recipients": [{ "id": "9" }] }),
        );

        assert_eq!(lines(&voice(&mut plugin, "9", json!("101"))).len(), 1);
        assert!(lines(&voice(&mut plugin, "9", json!({ "bad": 1 }))).len() <= 1);
    }
}
