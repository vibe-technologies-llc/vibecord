use serde_json::{Value, json};
use vibecord_control::known::channel_typing;
use vibecord_plugin_api::{
    ControlRefusal, Dispatch, DispatchFlow, GatewayCommand, HookContext, Opcode, Plugin,
    PluginMeta, PluginSettings, SendFlow, SettingSpec, Snowflake, Timestamp,
};

use crate::{
    bounded::Bounded,
    mutes::{self, Mutes},
};

const READY: &str = "READY";
const TYPING_START: &str = "TYPING_START";
const MESSAGE_CREATE: &str = "MESSAGE_CREATE";
const CHANNEL_DELETE: &str = "CHANNEL_DELETE";
const INCLUDE_MUTED: &str = "include_muted";
const INCLUDE_BLOCKED: &str = "include_blocked";
const TYPING_DURATION_MILLIS: i64 = 10_000;
const MAX_TYPING_CHANNELS: usize = 256;
const MAX_TYPERS_PER_CHANNEL: usize = 32;

static META: PluginMeta = PluginMeta {
    id: channel_typing::ID,
    name: "Channel Typing",
    description: "Shows a typing mark on each channel row in a server's channel list while \
                  someone is typing there. Phoenix redraws a row only when something else about it \
                  changes, so for now a mark can appear late and stay after the typing ends. Works \
                  through the in-client layer (the channel-typing hook) and sends nothing.",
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

struct ActiveChannel {
    guild: Option<Snowflake>,
    typers: Bounded<Snowflake, Timestamp>,
}

pub struct ChannelTyping {
    include_muted: bool,
    include_blocked: bool,
    typing: Bounded<Snowflake, ActiveChannel>,
    mutes: Mutes,
}

impl Default for ChannelTyping {
    fn default() -> Self {
        Self {
            include_muted: false,
            include_blocked: false,
            typing: Bounded::new(MAX_TYPING_CHANNELS),
            mutes: Mutes::default(),
        }
    }
}

fn expiry(now: Timestamp) -> Timestamp {
    Timestamp::from_unix_millis(now.unix_millis.saturating_add(TYPING_DURATION_MILLIS))
}

impl ChannelTyping {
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

        let guild = Snowflake::field(data, "guild_id")
            .or_else(|| context.session.guild_of_channel(channel));

        if !self.typing.contains(&channel) {
            self.typing.insert(
                channel,
                ActiveChannel {
                    guild,
                    typers: Bounded::new(MAX_TYPERS_PER_CHANNEL),
                },
            );
        }

        if let Some(active) = self.typing.get_mut(&channel) {
            active.typers.insert(user, expiry(context.now));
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
            Some(active) => {
                active.typers.remove(&author);
                active.typers.is_empty()
            }

            None => return,
        };

        if empty {
            self.typing.remove(&channel);
        }
    }

    fn prune_expired(&mut self, now: Timestamp) {
        let channels: Vec<Snowflake> = self.typing.keys().copied().collect();

        for channel in channels {
            let empty = match self.typing.get_mut(&channel) {
                Some(ActiveChannel { typers, .. }) => {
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

    fn shows(&self, context: HookContext<'_>, channel: Snowflake, active: &ActiveChannel) -> bool {
        let muted = !self.include_muted
            && self
                .mutes
                .is_muted(Some(channel), active.guild, context.now);

        !muted
            && active.typers.keys().any(|user| {
                !context.session.is_self(*user)
                    && (self.include_blocked || !context.session.blocked_users.contains(user))
            })
    }

    fn active_channels(&mut self, context: HookContext<'_>) -> Vec<u64> {
        self.prune_expired(context.now);

        let mut channels: Vec<u64> = self
            .typing
            .keys()
            .copied()
            .filter(|channel| {
                self.typing
                    .get(channel)
                    .is_some_and(|active| self.shows(context, *channel, active))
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

    fn wants_command(&self, op: Opcode) -> bool {
        !self.include_muted && op == Opcode::IDENTIFY
    }

    fn on_command(&mut self, _context: HookContext<'_>, command: &mut GatewayCommand) -> SendFlow {
        mutes::ask_for_full_guild_settings(&mut command.data);

        SendFlow::Forward
    }

    fn wants_dispatch(&self, name: &str) -> bool {
        matches!(name, TYPING_START | MESSAGE_CREATE | CHANNEL_DELETE) || mutes::observes(name)
    }

    fn on_dispatch(&mut self, context: HookContext<'_>, event: &mut Dispatch) -> DispatchFlow {
        self.mutes.observe(event);

        let data = &event.data;

        match event.name.as_str() {
            READY => self.typing.clear(),
            TYPING_START => self.note_typing(context, data),
            MESSAGE_CREATE => self.clear_typer(data),

            CHANNEL_DELETE => {
                if let Some(id) = Snowflake::field(data, "id") {
                    self.typing.remove(&id);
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
            "USER_GUILD_SETTINGS_UPDATE",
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

    #[test]
    fn sign_in_asks_for_every_mute_unless_muted_channels_are_included() {
        let session = Session::default();
        let mut plugin = ChannelTyping::default();
        let mut identify = GatewayCommand {
            op: Opcode::IDENTIFY,
            data: json!({
                "client_state": {
                    "user_guild_settings_version": 4,
                    "guild_versions": { "1": "2" }
                }
            }),
        };

        plugin.on_command(ctx(&session, NOW), &mut identify);

        assert!(plugin.wants_command(Opcode::IDENTIFY));
        assert_eq!(
            identify.data["client_state"],
            json!({ "user_guild_settings_version": -1, "guild_versions": {} })
        );

        reconfigure(&mut plugin, json!({ "include_muted": true }));

        assert!(!plugin.wants_command(Opcode::IDENTIFY));
    }
}
