use std::collections::{HashMap, HashSet};

use http::Method;
use serde_json::{Value, json};
use vibecord_plugin_api::{
    Condition, Dispatch, DispatchFlow, HookContext, Plugin, PluginMeta, PluginSettings,
    RequestFlow, RequestHead, RestRequest, SettingSpec, Snowflake,
};

use crate::{routes, terms};

const SUPPRESS_NOTIFICATIONS: u64 = 1 << 12;
const EPHEMERAL: u64 = 1 << 6;
const DIRECT_MESSAGE: u64 = 1;
const GROUP_DIRECT_MESSAGE: u64 = 3;
const ACK_ROUTE: &[&str] = &["channels", "*", "messages", "*", "ack"];

static META: PluginMeta = PluginMeta {
    id: "one-ping-per-dm",
    name: "One Ping Per DM",
    description: "Only the first unread message of a DM notifies you; the rest arrive silently until you read it.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[],
    chat_commands: &[],
    settings: &[
        SettingSpec::choice(
            "channels",
            "Which DMs it applies to.",
            "all",
            &[
                ("all", "All"),
                ("direct-messages", "Direct messages"),
                ("group-dms", "Group DMs"),
            ],
        ),
        SettingSpec::bool(
            "allow_mentions",
            "Still notify for every message that mentions you.",
            false,
        ),
        SettingSpec::bool(
            "allow_everyone",
            "Still notify for every @everyone or @here in a group DM.",
            false,
        )
        .requires(&[Condition::IsNot("channels", "direct-messages")]),
        SettingSpec::text(
            "ignore_users",
            "User ids whose every message notifies you, separated by commas.",
            "",
        ),
    ],
};

pub struct OnePingPerDm {
    direct_messages: bool,
    group_dms: bool,
    allow_mentions: bool,
    allow_everyone: bool,
    ignored_users: HashSet<Snowflake>,
    channel_types: HashMap<Snowflake, u64>,
    pinged: HashSet<Snowflake>,
}

impl Default for OnePingPerDm {
    fn default() -> Self {
        Self {
            direct_messages: true,
            group_dms: true,
            allow_mentions: false,
            allow_everyone: false,
            ignored_users: HashSet::new(),
            channel_types: HashMap::new(),
            pinged: HashSet::new(),
        }
    }
}

fn flags(message: &Value) -> u64 {
    message.get("flags").and_then(Value::as_u64).unwrap_or(0)
}

impl OnePingPerDm {
    fn learn_channel(&mut self, channel: &Value) {
        if let (Some(id), Some(kind)) = (
            Snowflake::field(channel, "id"),
            channel.get("type").and_then(Value::as_u64),
        ) && matches!(kind, DIRECT_MESSAGE | GROUP_DIRECT_MESSAGE)
        {
            self.channel_types.insert(id, kind);
        }
    }

    fn applies_to(&self, kind: u64) -> bool {
        match kind {
            DIRECT_MESSAGE => self.direct_messages,
            GROUP_DIRECT_MESSAGE => self.group_dms,
            _ => false,
        }
    }

    fn may_ping_again(&self, own_id: Option<Snowflake>, message: &Value) -> bool {
        let mentions_user = own_id.is_some_and(|own| {
            message
                .get("mentions")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .any(|mentioned| Snowflake::field(mentioned, "id") == Some(own))
        });
        let mentions_everyone = message.get("mention_everyone") == Some(&json!(true));
        let ignored = message
            .get("author")
            .and_then(|author| Snowflake::field(author, "id"))
            .is_some_and(|author| self.ignored_users.contains(&author));

        ignored
            || (self.allow_mentions && mentions_user)
            || (self.allow_everyone && mentions_everyone)
    }

    fn on_message(&mut self, own_id: Option<Snowflake>, message: &mut Value) {
        let Some(channel) = Snowflake::field(message, "channel_id") else {
            return;
        };

        if message.get("guild_id").is_some() || flags(message) & EPHEMERAL != 0 {
            return;
        }

        let author = message
            .get("author")
            .and_then(|author| Snowflake::field(author, "id"));

        if author.is_some() && author == own_id {
            self.pinged.remove(&channel);
            return;
        }

        let kind = message
            .get("channel_type")
            .and_then(Value::as_u64)
            .or_else(|| self.channel_types.get(&channel).copied())
            .unwrap_or(DIRECT_MESSAGE);

        if !self.applies_to(kind) {
            return;
        }

        let first = self.pinged.insert(channel);

        if !first && !self.may_ping_again(own_id, message) {
            message["flags"] = json!(flags(message) | SUPPRESS_NOTIFICATIONS);
        }
    }
}

impl Plugin for OnePingPerDm {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn configure(&mut self, settings: &PluginSettings) {
        let channels = settings.text("channels");

        self.direct_messages = channels != "group-dms";
        self.group_dms = channels != "direct-messages";
        self.allow_mentions = settings.bool("allow_mentions");
        self.allow_everyone = settings.bool("allow_everyone");
        self.ignored_users = terms::ids(settings.text("ignore_users"));
    }

    fn wants_dispatch(&self, name: &str) -> bool {
        matches!(
            name,
            "READY" | "CHANNEL_CREATE" | "MESSAGE_CREATE" | "MESSAGE_ACK"
        )
    }

    fn on_dispatch(&mut self, context: HookContext<'_>, event: &mut Dispatch) -> DispatchFlow {
        match event.name.as_str() {
            "READY" => {
                let channels = event
                    .data
                    .get("private_channels")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();

                for channel in &channels {
                    self.learn_channel(channel);
                }
            }

            "CHANNEL_CREATE" => self.learn_channel(&event.data),

            "MESSAGE_ACK" => {
                if let Some(channel) = Snowflake::field(&event.data, "channel_id") {
                    self.pinged.remove(&channel);
                }
            }

            _ => self.on_message(context.session.user_id, &mut event.data),
        }

        DispatchFlow::Forward
    }

    fn wants_request(&self, head: &RequestHead) -> bool {
        !self.pinged.is_empty() && head.matches(&Method::POST, ACK_ROUTE)
    }

    fn on_request(&mut self, _context: HookContext<'_>, request: &mut RestRequest) -> RequestFlow {
        if let Some(channel) = routes::channel_of(&request.head) {
            self.pinged.remove(&channel);
        }

        RequestFlow::Forward
    }
}

#[cfg(test)]
mod tests {
    use vibecord_plugin_api::Session;

    use super::*;
    use crate::testing::{configured, context, request};

    fn session() -> Session {
        Session {
            user_id: Some(Snowflake(7)),
            ..Session::default()
        }
    }

    fn run(plugin: &mut OnePingPerDm, name: &str, data: Value) -> Value {
        let session = session();
        let mut event = Dispatch::new(name, Some(1), data);

        plugin.on_dispatch(context(&session), &mut event);

        event.data
    }

    fn from(author: u64, channel: u64) -> Value {
        json!({ "id": "1", "channel_id": channel.to_string(), "author": { "id": author.to_string() }, "content": "hi", "flags": 0 })
    }

    fn silenced(message: &Value) -> bool {
        flags(message) & SUPPRESS_NOTIFICATIONS != 0
    }

    #[test]
    fn only_the_first_unread_message_pings_until_read() {
        let mut plugin = configured(OnePingPerDm::default(), json!({}));

        let first = run(&mut plugin, "MESSAGE_CREATE", from(8, 20));
        let second = run(&mut plugin, "MESSAGE_CREATE", from(8, 20));
        let elsewhere = run(&mut plugin, "MESSAGE_CREATE", from(9, 21));

        assert!(!silenced(&first));
        assert!(silenced(&second));
        assert!(!silenced(&elsewhere));

        run(
            &mut plugin,
            "MESSAGE_ACK",
            json!({ "channel_id": "20", "message_id": "1" }),
        );

        assert!(!silenced(&run(&mut plugin, "MESSAGE_CREATE", from(8, 20))));
        assert!(silenced(&run(&mut plugin, "MESSAGE_CREATE", from(8, 20))));

        let session = session();
        let mut ack = request(
            Method::POST,
            "/api/v9/channels/20/messages/1/ack",
            json!({}),
        );

        assert!(plugin.wants_request(&ack.head));
        assert_eq!(
            plugin.on_request(context(&session), &mut ack),
            RequestFlow::Forward
        );
        assert!(!silenced(&run(&mut plugin, "MESSAGE_CREATE", from(8, 20))));

        run(&mut plugin, "MESSAGE_CREATE", from(7, 20));

        assert!(!silenced(&run(&mut plugin, "MESSAGE_CREATE", from(8, 20))));
    }

    #[test]
    fn servers_and_unchosen_dm_kinds_are_left_alone() {
        let mut plugin = configured(
            OnePingPerDm::default(),
            json!({ "channels": "direct-messages" }),
        );

        run(
            &mut plugin,
            "READY",
            json!({ "private_channels": [{ "id": "30", "type": 3 }] }),
        );

        let mut in_server = from(8, 40);

        in_server["guild_id"] = json!("50");

        for _ in 0..2 {
            assert!(!silenced(&run(
                &mut plugin,
                "MESSAGE_CREATE",
                in_server.clone()
            )));
            assert!(!silenced(&run(&mut plugin, "MESSAGE_CREATE", from(8, 30))));
        }
    }

    #[test]
    fn mentions_and_everyone_may_still_ping() {
        let mut plugin = configured(
            OnePingPerDm::default(),
            json!({ "allow_mentions": true, "allow_everyone": true }),
        );
        let mut mention = from(8, 20);
        let mut everyone = from(8, 20);

        mention["mentions"] = json!([{ "id": "7" }]);
        everyone["mention_everyone"] = json!(true);

        run(&mut plugin, "MESSAGE_CREATE", from(8, 20));

        assert!(!silenced(&run(&mut plugin, "MESSAGE_CREATE", mention)));
        assert!(!silenced(&run(&mut plugin, "MESSAGE_CREATE", everyone)));
        assert!(silenced(&run(&mut plugin, "MESSAGE_CREATE", from(8, 20))));
    }

    #[test]
    fn a_mention_that_pinged_counts_as_the_ping() {
        let mut plugin = configured(OnePingPerDm::default(), json!({ "allow_mentions": true }));
        let mut mention = from(8, 20);

        mention["mentions"] = json!([{ "id": "7" }]);

        assert!(!silenced(&run(&mut plugin, "MESSAGE_CREATE", mention)));
        assert!(silenced(&run(&mut plugin, "MESSAGE_CREATE", from(8, 20))));
    }

    #[test]
    fn listed_users_ping_every_time_and_others_do_not() {
        let mut plugin = configured(OnePingPerDm::default(), json!({ "ignore_users": "8" }));

        for _ in 0..3 {
            assert!(!silenced(&run(&mut plugin, "MESSAGE_CREATE", from(8, 20))));
        }

        run(&mut plugin, "MESSAGE_CREATE", from(9, 21));

        assert!(silenced(&run(&mut plugin, "MESSAGE_CREATE", from(9, 21))));
    }
}
