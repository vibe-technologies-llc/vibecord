use serde_json::{Value, json};
use vibecord_control::known::channel_typing;
use vibecord_plugin_api::{
    ControlRefusal, Dispatch, DispatchFlow, HookContext, Plugin, PluginMeta, PluginSettings,
    SettingSpec, Snowflake, Timestamp,
};

use crate::bounded::Bounded;

const READY: &str = "READY";
const TYPING_START: &str = "TYPING_START";
const MESSAGE_CREATE: &str = "MESSAGE_CREATE";
const USER_GUILD_SETTINGS_UPDATE: &str = "USER_GUILD_SETTINGS_UPDATE";
const GUILD_CREATE: &str = "GUILD_CREATE";
const GUILD_DELETE: &str = "GUILD_DELETE";
const CHANNEL_CREATE: &str = "CHANNEL_CREATE";
const CHANNEL_UPDATE: &str = "CHANNEL_UPDATE";
const CHANNEL_DELETE: &str = "CHANNEL_DELETE";
const THREAD_CREATE: &str = "THREAD_CREATE";
const WATCHED_EVENTS: [&str; 10] = [
    READY,
    TYPING_START,
    MESSAGE_CREATE,
    USER_GUILD_SETTINGS_UPDATE,
    GUILD_CREATE,
    GUILD_DELETE,
    CHANNEL_CREATE,
    CHANNEL_UPDATE,
    CHANNEL_DELETE,
    THREAD_CREATE,
];
const INCLUDE_MUTED: &str = "include_muted";
const INCLUDE_BLOCKED: &str = "include_blocked";
const TYPING_DURATION_MILLIS: i64 = 10_000;
const MAX_TYPING_CHANNELS: usize = 256;
const MAX_TYPERS_PER_CHANNEL: usize = 32;
const MAX_GUILDS: usize = 512;
const MAX_OVERRIDES_PER_GUILD: usize = 1024;
const MAX_CHANNELS: usize = 16_384;

static META: PluginMeta = PluginMeta {
    id: channel_typing::ID,
    name: "Channel Typing",
    description: "Shows a typing mark on each channel row in a server's channel list while \
                  someone is typing there. Works through the in-client layer (the \
                  channel-typing hook) and sends nothing.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[],
    chat_commands: &[],
    settings: &[
        SettingSpec::bool(
            INCLUDE_MUTED,
            "Show typing marks in muted servers, categories and channels.",
            false,
        ),
        SettingSpec::bool(
            INCLUDE_BLOCKED,
            "Count blocked users as typing in a channel.",
            false,
        ),
    ],
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Mute {
    until: Option<Timestamp>,
}

impl Mute {
    fn of(value: &Value) -> Option<Self> {
        (value.get("muted").and_then(Value::as_bool) == Some(true)).then(|| Self {
            until: value
                .pointer("/mute_config/end_time")
                .and_then(Value::as_str)
                .and_then(Timestamp::parse_iso8601),
        })
    }

    fn holds(self, now: Timestamp) -> bool {
        self.until.is_none_or(|until| until > now)
    }
}

struct GuildMutes {
    server: Option<Mute>,
    channels: Bounded<Snowflake, Mute>,
}

pub struct ChannelTyping {
    include_muted: bool,
    include_blocked: bool,
    typing: Bounded<Snowflake, Bounded<Snowflake, Timestamp>>,
    mutes: Bounded<Option<Snowflake>, GuildMutes>,
    parents: Bounded<Snowflake, Snowflake>,
    channel_guilds: Bounded<Snowflake, Snowflake>,
}

impl Default for ChannelTyping {
    fn default() -> Self {
        Self {
            include_muted: false,
            include_blocked: false,
            typing: Bounded::new(MAX_TYPING_CHANNELS),
            mutes: Bounded::new(MAX_GUILDS),
            parents: Bounded::new(MAX_CHANNELS),
            channel_guilds: Bounded::new(MAX_CHANNELS),
        }
    }
}

fn items(value: Option<&Value>) -> impl Iterator<Item = &Value> {
    value.and_then(Value::as_array).into_iter().flatten()
}

fn expiry(now: Timestamp) -> Timestamp {
    Timestamp::from_unix_millis(now.unix_millis.saturating_add(TYPING_DURATION_MILLIS))
}

impl ChannelTyping {
    fn observe_settings_list(&mut self, settings: Option<&Value>) {
        let Some(settings) = settings else {
            return;
        };

        let partial = settings.get("partial").and_then(Value::as_bool) == Some(true);
        let entries = settings.get("entries").unwrap_or(settings);

        if !partial {
            self.mutes.clear();
        }

        for entry in items(Some(entries)) {
            self.observe_settings(entry);
        }
    }

    fn observe_settings(&mut self, entry: &Value) {
        if !entry.is_object() {
            return;
        }

        let guild = Snowflake::field(entry, "guild_id");
        let mut channels = Bounded::new(MAX_OVERRIDES_PER_GUILD);

        for channel in items(entry.get("channel_overrides")) {
            if let (Some(id), Some(mute)) =
                (Snowflake::field(channel, "channel_id"), Mute::of(channel))
            {
                channels.insert(id, mute);
            }
        }

        self.mutes.insert(
            guild,
            GuildMutes {
                server: Mute::of(entry),
                channels,
            },
        );
    }

    fn observe_guild(&mut self, guild: &Value) {
        let guild_id = Snowflake::field(guild, "id");

        for channel in items(guild.get("channels")).chain(items(guild.get("threads"))) {
            self.observe_channel(channel, guild_id);
        }
    }

    fn observe_channel(&mut self, channel: &Value, fallback_guild: Option<Snowflake>) {
        let Some(id) = Snowflake::field(channel, "id") else {
            return;
        };

        if let Some(guild_id) = fallback_guild.or_else(|| Snowflake::field(channel, "guild_id")) {
            self.channel_guilds.insert(id, guild_id);
        }

        match Snowflake::field(channel, "parent_id") {
            Some(parent) => self.parents.insert(id, parent),
            None => self.parents.remove(&id),
        }
    }

    fn forget_guild(&mut self, guild: &Value) {
        if guild.get("unavailable").and_then(Value::as_bool) == Some(true) {
            return;
        }

        let Some(guild_id) = Snowflake::field(guild, "id") else {
            return;
        };

        let channels: Vec<Snowflake> = self
            .channel_guilds
            .keys()
            .copied()
            .filter(|channel| self.channel_guilds.get(channel) == Some(&guild_id))
            .collect();

        for channel in channels {
            self.channel_guilds.remove(&channel);
            self.parents.remove(&channel);
            self.typing.remove(&channel);
        }
    }

    fn note_typing(&mut self, context: HookContext<'_>, data: &Value) {
        let Some(channel) = Snowflake::field(data, "channel_id") else {
            return;
        };
        let Some(user) = Snowflake::field(data, "user_id") else {
            return;
        };

        if context.session.is_self(user) {
            return;
        }

        if let Some(guild_id) = Snowflake::field(data, "guild_id") {
            self.channel_guilds.insert(channel, guild_id);
        }

        let until = expiry(context.now);

        if !self.typing.contains(&channel) {
            self.typing
                .insert(channel, Bounded::new(MAX_TYPERS_PER_CHANNEL));
        }

        if let Some(typers) = self.typing.get_mut(&channel) {
            typers.insert(user, until);
        }
    }

    fn clear_typer(&mut self, data: &Value) {
        let Some(channel) = Snowflake::field(data, "channel_id") else {
            return;
        };
        let Some(author) = data
            .get("author")
            .and_then(|author| Snowflake::field(author, "id"))
        else {
            return;
        };

        let empty = match self.typing.get_mut(&channel) {
            Some(typers) => {
                typers.remove(&author);
                typers.is_empty()
            }

            None => return,
        };

        if empty {
            self.typing.remove(&channel);
        }
    }

    fn lineage(&self, channel: Snowflake) -> impl Iterator<Item = Snowflake> {
        let parent = self.parents.get(&channel).copied();
        let grandparent = parent.and_then(|parent| self.parents.get(&parent).copied());

        [Some(channel), parent, grandparent].into_iter().flatten()
    }

    fn is_muted(&self, context: HookContext<'_>, channel: Snowflake) -> bool {
        let guild = context
            .session
            .guild_of_channel(channel)
            .or_else(|| self.channel_guilds.get(&channel).copied());

        let Some(mutes) = self.mutes.get(&guild) else {
            return false;
        };

        mutes.server.is_some_and(|mute| mute.holds(context.now))
            || self.lineage(channel).any(|ancestor| {
                mutes
                    .channels
                    .get(&ancestor)
                    .is_some_and(|mute| mute.holds(context.now))
            })
    }

    fn prune_expired(&mut self, now: Timestamp) {
        let channels: Vec<Snowflake> = self.typing.keys().copied().collect();

        for channel in channels {
            let empty = match self.typing.get_mut(&channel) {
                Some(typers) => {
                    let expired: Vec<Snowflake> = typers
                        .keys()
                        .copied()
                        .filter(|user| typers.get(user).is_none_or(|until| *until <= now))
                        .collect();

                    for user in expired {
                        typers.remove(&user);
                    }

                    typers.is_empty()
                }

                None => false,
            };

            if empty {
                self.typing.remove(&channel);
            }
        }
    }

    fn active_channels(&mut self, context: HookContext<'_>) -> Vec<u64> {
        self.prune_expired(context.now);

        let mut channels: Vec<u64> = self
            .typing
            .keys()
            .copied()
            .filter(|&channel| self.include_muted || !self.is_muted(context, channel))
            .filter(|&channel| {
                self.typing.get(&channel).is_some_and(|typers| {
                    typers.keys().copied().any(|user| {
                        !context.session.is_self(user)
                            && (self.include_blocked
                                || !context.session.blocked_users.contains(&user))
                    })
                })
            })
            .map(|channel| channel.0)
            .collect();

        channels.sort_unstable();
        channels
    }
}

impl Plugin for ChannelTyping {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn configure(&mut self, settings: &PluginSettings) {
        self.include_muted = settings.bool(INCLUDE_MUTED);
        self.include_blocked = settings.bool(INCLUDE_BLOCKED);
    }

    fn wants_dispatch(&self, name: &str) -> bool {
        WATCHED_EVENTS.contains(&name)
    }

    fn on_dispatch(&mut self, context: HookContext<'_>, event: &mut Dispatch) -> DispatchFlow {
        let data = &event.data;

        match event.name.as_str() {
            READY => {
                self.typing.clear();
                self.parents.clear();
                self.channel_guilds.clear();
                self.observe_settings_list(data.get("user_guild_settings"));

                for guild in items(data.get("guilds")) {
                    self.observe_guild(guild);
                }
            }

            TYPING_START => self.note_typing(context, data),
            MESSAGE_CREATE => self.clear_typer(data),
            USER_GUILD_SETTINGS_UPDATE => self.observe_settings(data),
            GUILD_CREATE => self.observe_guild(data),
            GUILD_DELETE => self.forget_guild(data),
            CHANNEL_CREATE | CHANNEL_UPDATE | THREAD_CREATE => self.observe_channel(data, None),

            CHANNEL_DELETE => {
                if let Some(id) = Snowflake::field(data, "id") {
                    self.typing.remove(&id);
                    self.parents.remove(&id);
                    self.channel_guilds.remove(&id);
                }
            }

            _ => {}
        }

        DispatchFlow::Forward
    }

    fn on_control(
        &mut self,
        context: HookContext<'_>,
        name: &str,
        _input: &Value,
    ) -> Result<Value, ControlRefusal> {
        if name != channel_typing::TYPING {
            return Err(ControlRefusal::UnknownControl);
        }

        let channels = self.active_channels(context);

        Ok(json!({ "channels": channels }))
    }
}

#[cfg(test)]
mod tests {
    use vibecord_plugin_api::Session;

    use super::*;
    use crate::testing::{NOW, configured, queued, reconfigure};

    fn at(offset_millis: i64) -> Timestamp {
        Timestamp::from_unix_millis(NOW.unix_millis + offset_millis)
    }

    fn ctx(session: &Session, now: Timestamp) -> HookContext<'_> {
        HookContext { session, now }
    }

    fn send(
        plugin: &mut ChannelTyping,
        session: &Session,
        now: Timestamp,
        name: &str,
        data: Value,
    ) {
        let mut event = Dispatch::new(name, None, data);

        assert_eq!(
            plugin.on_dispatch(ctx(session, now), &mut event),
            DispatchFlow::Forward
        );
    }

    fn ask(plugin: &mut ChannelTyping, session: &Session, now: Timestamp) -> Value {
        plugin
            .on_control(ctx(session, now), channel_typing::TYPING, &Value::Null)
            .unwrap()
    }

    fn session_with_self_and_blocked() -> Session {
        let mut session = Session::default();

        session.observe(&Dispatch::new(
            READY,
            None,
            json!({
                "user": { "id": "1" },
                "relationships": [{ "id": "99", "type": 2 }],
                "guilds": [{
                    "id": "10",
                    "channels": [
                        { "id": "100" },
                        { "id": "200", "parent_id": "20" },
                        { "id": "201", "parent_id": "20" },
                        { "id": "300" }
                    ],
                    "threads": [
                        { "id": "202", "parent_id": "200" }
                    ]
                }, {
                    "id": "11",
                    "channels": [{ "id": "400" }]
                }]
            }),
        ));

        session
    }

    #[test]
    fn tracks_typing_until_ten_second_expiry_and_sends_nothing() {
        let session = session_with_self_and_blocked();
        let mut plugin = ChannelTyping::default();

        send(
            &mut plugin,
            &session,
            at(0),
            TYPING_START,
            json!({ "channel_id": "100", "guild_id": "10", "user_id": "2" }),
        );
        send(
            &mut plugin,
            &session,
            at(3_000),
            TYPING_START,
            json!({ "channel_id": "300", "guild_id": "10", "user_id": "3" }),
        );

        assert_eq!(
            ask(&mut plugin, &session, at(9_999)),
            json!({ "channels": [100, 300] })
        );
        assert_eq!(
            ask(&mut plugin, &session, at(10_000)),
            json!({ "channels": [300] })
        );
        assert_eq!(
            ask(&mut plugin, &session, at(12_999)),
            json!({ "channels": [300] })
        );
        assert_eq!(
            ask(&mut plugin, &session, at(13_000)),
            json!({ "channels": [] })
        );

        let effects = queued(&mut plugin);

        assert!(effects.fetches.is_empty());
        assert!(effects.gateway.is_empty());
        assert!(effects.notices.is_empty());
        assert!(effects.timers.is_empty());
    }

    #[test]
    fn message_create_clears_only_that_authors_typing_in_that_channel() {
        let session = session_with_self_and_blocked();
        let mut plugin = ChannelTyping::default();

        send(
            &mut plugin,
            &session,
            at(0),
            TYPING_START,
            json!({ "channel_id": "100", "user_id": "2" }),
        );
        send(
            &mut plugin,
            &session,
            at(0),
            TYPING_START,
            json!({ "channel_id": "100", "user_id": "3" }),
        );
        send(
            &mut plugin,
            &session,
            at(0),
            TYPING_START,
            json!({ "channel_id": "300", "user_id": "2" }),
        );

        send(
            &mut plugin,
            &session,
            at(1_000),
            MESSAGE_CREATE,
            json!({ "channel_id": "100", "author": { "id": "2" } }),
        );

        assert_eq!(
            ask(&mut plugin, &session, at(1_000)),
            json!({ "channels": [100, 300] })
        );

        send(
            &mut plugin,
            &session,
            at(1_500),
            MESSAGE_CREATE,
            json!({ "channel_id": "100", "author": { "id": "3" } }),
        );

        assert_eq!(
            ask(&mut plugin, &session, at(1_500)),
            json!({ "channels": [300] })
        );
    }

    #[test]
    fn own_typing_never_counts_and_ready_clears_previous_typing() {
        let session = session_with_self_and_blocked();
        let mut plugin = configured(
            ChannelTyping::default(),
            json!({ "include_muted": true, "include_blocked": true }),
        );

        send(
            &mut plugin,
            &session,
            at(0),
            TYPING_START,
            json!({ "channel_id": "100", "user_id": "1" }),
        );

        assert_eq!(
            ask(&mut plugin, &session, at(500)),
            json!({ "channels": [] })
        );

        send(
            &mut plugin,
            &session,
            at(500),
            TYPING_START,
            json!({ "channel_id": "100", "user_id": "2" }),
        );

        assert_eq!(
            ask(&mut plugin, &session, at(600)),
            json!({ "channels": [100] })
        );

        send(&mut plugin, &session, at(700), READY, json!({}));

        assert_eq!(
            ask(&mut plugin, &session, at(700)),
            json!({ "channels": [] })
        );
    }

    #[test]
    fn excludes_muted_servers_categories_and_channels_until_included_or_unmuted() {
        let session = session_with_self_and_blocked();
        let mut plugin = ChannelTyping::default();

        send(
            &mut plugin,
            &session,
            at(0),
            READY,
            json!({
                "guilds": [{
                    "id": "10",
                    "channels": [
                        { "id": "100" },
                        { "id": "200", "parent_id": "20" },
                        { "id": "300" }
                    ],
                    "threads": [
                        { "id": "202", "parent_id": "200" }
                    ]
                }, {
                    "id": "11",
                    "channels": [{ "id": "400" }]
                }],
                "user_guild_settings": {
                    "partial": false,
                    "entries": [
                        {
                            "guild_id": "10",
                            "muted": false,
                            "channel_overrides": [
                                { "channel_id": "100", "muted": true },
                                { "channel_id": "20", "muted": true },
                                {
                                    "channel_id": "300",
                                    "muted": true,
                                    "mute_config": { "end_time": "2020-01-01T00:00:00+00:00" }
                                }
                            ]
                        },
                        {
                            "guild_id": "11",
                            "muted": true,
                            "channel_overrides": []
                        }
                    ]
                }
            }),
        );

        for channel in ["100", "200", "202", "300", "400"] {
            send(
                &mut plugin,
                &session,
                at(0),
                TYPING_START,
                json!({ "channel_id": channel, "user_id": "2" }),
            );
        }

        assert_eq!(
            ask(&mut plugin, &session, at(1_000)),
            json!({ "channels": [300] })
        );

        reconfigure(&mut plugin, json!({ "include_muted": true }));

        assert_eq!(
            ask(&mut plugin, &session, at(1_000)),
            json!({ "channels": [100, 200, 202, 300, 400] })
        );

        reconfigure(&mut plugin, json!({ "include_muted": false }));

        send(
            &mut plugin,
            &session,
            at(1_500),
            USER_GUILD_SETTINGS_UPDATE,
            json!({ "guild_id": "11", "muted": false, "channel_overrides": [] }),
        );

        assert_eq!(
            ask(&mut plugin, &session, at(1_500)),
            json!({ "channels": [300, 400] })
        );
    }

    #[test]
    fn excludes_blocked_users_unless_include_blocked_is_on() {
        let session = session_with_self_and_blocked();
        let mut plugin = ChannelTyping::default();

        send(
            &mut plugin,
            &session,
            at(0),
            TYPING_START,
            json!({ "channel_id": "100", "user_id": "99" }),
        );
        send(
            &mut plugin,
            &session,
            at(0),
            TYPING_START,
            json!({ "channel_id": "300", "user_id": "99" }),
        );
        send(
            &mut plugin,
            &session,
            at(0),
            TYPING_START,
            json!({ "channel_id": "300", "user_id": "2" }),
        );

        assert_eq!(
            ask(&mut plugin, &session, at(1_000)),
            json!({ "channels": [300] })
        );

        reconfigure(&mut plugin, json!({ "include_blocked": true }));

        assert_eq!(
            ask(&mut plugin, &session, at(1_000)),
            json!({ "channels": [100, 300] })
        );
    }

    #[test]
    fn channel_storage_is_bounded_and_unknown_controls_are_refused() {
        let session = Session::default();
        let mut plugin = ChannelTyping::default();

        for id in 1..=(MAX_TYPING_CHANNELS as u64 + 5) {
            send(
                &mut plugin,
                &session,
                at(0),
                TYPING_START,
                json!({ "channel_id": id.to_string(), "user_id": "2" }),
            );
        }

        let answer = ask(&mut plugin, &session, at(1_000));
        let channels = answer["channels"].as_array().unwrap();

        assert_eq!(channels.len(), MAX_TYPING_CHANNELS);
        assert_eq!(channels.first().and_then(Value::as_u64), Some(6));
        assert_eq!(
            channels.last().and_then(Value::as_u64),
            Some(MAX_TYPING_CHANNELS as u64 + 5)
        );
        assert_eq!(
            plugin.on_control(ctx(&session, at(1_000)), "other", &Value::Null),
            Err(ControlRefusal::UnknownControl)
        );
    }
}
