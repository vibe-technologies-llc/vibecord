use std::collections::{HashMap, HashSet};

use http::Method;
use serde_json::Value;
use vibecord_control::known::silent_typing;
use vibecord_plugin_api::{
    Condition, Dispatch, DispatchFlow, HookContext, Plugin, PluginMeta, PluginSettings,
    RequestFlow, RequestHead, RestRequest, SettingSpec, Snowflake, SyntheticResponse, Timestamp,
};

use crate::{bounded::Bounded, terms};

const HIDE_OTHERS: &str = "hide_others";
const OTHERS_MODE: &str = "others_mode";
const OTHERS_SERVERS: &str = "others_servers";
const OTHERS_CHANNELS: &str = "others_channels";
const SHOW_IN_VOICE: &str = "show_in_voice_chats";
const RESUME_SECONDS: &str = "resume_seconds";
const EVERYWHERE: &str = "everywhere";
const LISTED: &str = "listed";
const UNLISTED: &str = "unlisted";
const VOICE_KINDS: &[u64] = &[2, 13];
const TRACKED_SENDS: usize = 200;
const MAX_RESUME_SECONDS: i64 = 600;

static META: PluginMeta = PluginMeta {
    id: silent_typing::ID,
    name: "Silent Typing",
    description: "Stops the client from telling others that you are typing, and from showing you \
                  as typing yourself.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[],
    chat_commands: &[],
    settings: &[
        SettingSpec::bool(
            HIDE_OTHERS,
            "Also hide other people's typing.",
            false,
        ),
        SettingSpec::choice(
            OTHERS_MODE,
            "Where other people's typing is hidden.",
            EVERYWHERE,
            &[
                (EVERYWHERE, "Everywhere"),
                (LISTED, "Only in the listed servers and channels"),
                (UNLISTED, "Everywhere but the listed servers and channels"),
            ],
        )
        .requires(&[Condition::On(HIDE_OTHERS)]),
        SettingSpec::text(
            OTHERS_SERVERS,
            "Ids of the listed servers, separated by commas.",
            "",
        )
        .requires(&[Condition::On(HIDE_OTHERS)]),
        SettingSpec::text(
            OTHERS_CHANNELS,
            "Ids of the listed channels, separated by commas.",
            "",
        )
        .requires(&[Condition::On(HIDE_OTHERS)]),
        SettingSpec::bool(
            SHOW_IN_VOICE,
            "Always show typing in the chats of voice channels.",
            true,
        )
        .requires(&[Condition::On(HIDE_OTHERS)]),
        SettingSpec::integer(
            RESUME_SECONDS,
            "After you send a message, show other people's typing in that channel for this many seconds (0 is off).",
            0,
            0,
            MAX_RESUME_SECONDS,
        )
        .requires(&[Condition::On(HIDE_OTHERS)]),
    ],
};

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Where {
    #[default]
    Everywhere,
    Listed,
    Unlisted,
}

pub struct SilentTyping {
    hide_others: bool,
    places: Where,
    servers: HashSet<Snowflake>,
    channels: HashSet<Snowflake>,
    show_in_voice: bool,
    resume_millis: i64,
    voice_channels: HashMap<Snowflake, Option<Snowflake>>,
    sent: Bounded<Snowflake, Timestamp>,
}

impl Default for SilentTyping {
    fn default() -> Self {
        Self {
            hide_others: false,
            places: Where::Everywhere,
            servers: HashSet::new(),
            channels: HashSet::new(),
            show_in_voice: true,
            resume_millis: 0,
            voice_channels: HashMap::new(),
            sent: Bounded::new(TRACKED_SENDS),
        }
    }
}

impl SilentTyping {
    fn learn_channel(&mut self, channel: &Value, guild: Option<Snowflake>) {
        let Some(id) = Snowflake::field(channel, "id") else {
            return;
        };
        let voice = channel
            .get("type")
            .and_then(Value::as_u64)
            .is_some_and(|kind| VOICE_KINDS.contains(&kind));

        if voice {
            let guild = guild.or_else(|| Snowflake::field(channel, "guild_id"));

            self.voice_channels.insert(id, guild);
        } else {
            self.voice_channels.remove(&id);
        }
    }

    fn learn_guild(&mut self, guild: &Value) {
        let id = Snowflake::field(guild, "id");
        let channels = guild.get("channels").and_then(Value::as_array);

        for channel in channels.into_iter().flatten() {
            self.learn_channel(channel, id);
        }
    }

    fn hides(&self, context: HookContext<'_>, event: &Value) -> bool {
        let Some(channel) = Snowflake::field(event, "channel_id") else {
            return false;
        };
        let typist = Snowflake::field(event, "user_id");

        if typist.is_some_and(|user| context.session.is_self(user)) {
            return false;
        }

        if self.show_in_voice && self.voice_channels.contains_key(&channel) {
            return false;
        }

        let resumed = self
            .sent
            .get(&channel)
            .is_some_and(|sent| context.now.unix_millis - sent.unix_millis < self.resume_millis);

        if resumed {
            return false;
        }

        let guild = Snowflake::field(event, "guild_id")
            .or_else(|| context.session.guild_of_channel(channel));
        let listed = self.channels.contains(&channel)
            || guild.is_some_and(|guild| self.servers.contains(&guild));

        match self.places {
            Where::Everywhere => true,
            Where::Listed => listed,
            Where::Unlisted => !listed,
        }
    }
}

impl Plugin for SilentTyping {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn configure(&mut self, settings: &PluginSettings) {
        self.hide_others = settings.bool(HIDE_OTHERS);
        self.places = match settings.text(OTHERS_MODE) {
            LISTED => Where::Listed,
            UNLISTED => Where::Unlisted,
            _ => Where::Everywhere,
        };
        self.servers = terms::ids(settings.text(OTHERS_SERVERS));
        self.channels = terms::ids(settings.text(OTHERS_CHANNELS));
        self.show_in_voice = settings.bool(SHOW_IN_VOICE);
        self.resume_millis = settings.integer(RESUME_SECONDS) * 1000;
    }

    fn wants_dispatch(&self, name: &str) -> bool {
        match name {
            "READY" | "GUILD_CREATE" | "CHANNEL_CREATE" | "CHANNEL_UPDATE" => true,
            "TYPING_START" => self.hide_others,
            "MESSAGE_CREATE" => self.hide_others && self.resume_millis > 0,
            _ => false,
        }
    }

    fn on_dispatch(&mut self, context: HookContext<'_>, event: &mut Dispatch) -> DispatchFlow {
        let data = &event.data;

        match event.name.as_str() {
            "TYPING_START" if self.hides(context, data) => return DispatchFlow::Drop,

            "MESSAGE_CREATE" => {
                let own = data
                    .get("author")
                    .and_then(|author| Snowflake::field(author, "id"))
                    .is_some_and(|author| context.session.is_self(author));

                if own && let Some(channel) = Snowflake::field(data, "channel_id") {
                    self.sent.insert(channel, context.now);
                }
            }

            "READY" => {
                let guilds = data.get("guilds").and_then(Value::as_array);

                for guild in guilds.into_iter().flatten() {
                    self.learn_guild(guild);
                }
            }

            "GUILD_CREATE" => self.learn_guild(data),
            "CHANNEL_CREATE" | "CHANNEL_UPDATE" => self.learn_channel(data, None),
            _ => {}
        }

        DispatchFlow::Forward
    }

    fn wants_request(&self, head: &RequestHead) -> bool {
        head.matches(&Method::POST, &["channels", "*", "typing"])
    }

    fn on_request(&mut self, _context: HookContext<'_>, _request: &mut RestRequest) -> RequestFlow {
        RequestFlow::Respond(SyntheticResponse::no_content())
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use vibecord_plugin_api::Session;

    use super::*;
    use crate::testing::{NOW, configured, context, head, request};

    fn typing(channel: u64, user: u64) -> Dispatch {
        Dispatch::new(
            "TYPING_START",
            None,
            json!({ "channel_id": channel.to_string(), "user_id": user.to_string() }),
        )
    }

    fn shown(plugin: &mut SilentTyping, session: &Session, mut event: Dispatch) -> bool {
        plugin.on_dispatch(context(session), &mut event) == DispatchFlow::Forward
    }

    fn own_session() -> Session {
        let mut session = Session {
            user_id: Some(Snowflake(1)),
            ..Session::default()
        };

        session.channel_guilds.insert(Snowflake(10), Snowflake(100));

        session
    }

    #[test]
    fn others_typing_stays_by_default() {
        let plugin = configured(SilentTyping::default(), json!({}));

        assert!(!plugin.wants_dispatch("TYPING_START"));
        assert!(!plugin.wants_dispatch("MESSAGE_CREATE"));
    }

    #[test]
    fn others_typing_is_hidden_where_the_lists_say() {
        let session = own_session();
        let mut everywhere = configured(SilentTyping::default(), json!({ "hide_others": true }));
        let mut listed = configured(
            SilentTyping::default(),
            json!({ "hide_others": true, "others_mode": "listed", "others_servers": "100" }),
        );
        let mut unlisted = configured(
            SilentTyping::default(),
            json!({ "hide_others": true, "others_mode": "unlisted", "others_channels": "11" }),
        );

        assert!(everywhere.wants_dispatch("TYPING_START"));
        assert!(!shown(&mut everywhere, &session, typing(10, 2)));
        assert!(shown(&mut everywhere, &session, typing(10, 1)));
        assert!(!shown(&mut listed, &session, typing(10, 2)));
        assert!(shown(&mut listed, &session, typing(11, 2)));
        assert!(!shown(&mut unlisted, &session, typing(10, 2)));
        assert!(shown(&mut unlisted, &session, typing(11, 2)));
    }

    #[test]
    fn voice_channel_chats_show_typing_unless_told_not_to() {
        let session = own_session();
        let guild = json!({ "guilds": [{ "id": "100", "channels": [{ "id": "20", "type": 2 }] }] });
        let mut shows = configured(SilentTyping::default(), json!({ "hide_others": true }));
        let mut hides = configured(
            SilentTyping::default(),
            json!({ "hide_others": true, "show_in_voice_chats": false }),
        );

        for plugin in [&mut shows, &mut hides] {
            shown(
                plugin,
                &session,
                Dispatch::new("READY", None, guild.clone()),
            );
        }

        assert!(shown(&mut shows, &session, typing(20, 2)));
        assert!(!shown(&mut hides, &session, typing(20, 2)));
    }

    #[test]
    fn a_send_shows_typing_again_in_that_channel_for_a_while() {
        let session = own_session();
        let mut plugin = configured(
            SilentTyping::default(),
            json!({ "hide_others": true, "resume_seconds": 5 }),
        );
        let sent = Dispatch::new(
            "MESSAGE_CREATE",
            None,
            json!({ "channel_id": "10", "author": { "id": "1" } }),
        );

        assert!(plugin.wants_dispatch("MESSAGE_CREATE"));
        assert!(shown(&mut plugin, &session, sent));
        assert!(shown(&mut plugin, &session, typing(10, 2)));
        assert!(!shown(&mut plugin, &session, typing(11, 2)));

        let later = HookContext {
            session: &session,
            now: Timestamp::from_unix_millis(NOW.unix_millis + 6000),
        };

        assert_eq!(
            plugin.on_dispatch(later, &mut typing(10, 2)),
            DispatchFlow::Drop
        );
    }

    #[test]
    fn swallows_typing_requests_only() {
        let mut plugin = SilentTyping::default();
        let session = Session::default();

        assert!(plugin.wants_request(&head(Method::POST, "/api/v9/channels/1/typing")));
        assert!(!plugin.wants_request(&head(Method::POST, "/api/v9/channels/1/messages")));
        assert_eq!(
            plugin.on_request(
                context(&session),
                &mut request(
                    Method::POST,
                    "/api/v9/channels/1/typing",
                    serde_json::json!({})
                )
            ),
            RequestFlow::Respond(SyntheticResponse::no_content())
        );
    }
}
