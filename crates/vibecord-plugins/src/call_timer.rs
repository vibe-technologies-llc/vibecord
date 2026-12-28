use serde_json::{Value, json};
use vibecord_control::known::call_timer;
use vibecord_plugin_api::{
    ControlRefusal, Dispatch, DispatchFlow, GatewayCommand, HookContext, Opcode, Plugin,
    PluginMeta, PluginSettings, SendFlow, SettingSpec, Snowflake, Timestamp,
};

const VOICE_STATE_UPDATE: &str = "VOICE_STATE_UPDATE";
const READY: &str = "READY";
const RESUMED: &str = "RESUMED";
const RECONNECT_GRACE_MILLIS: i64 = 60_000;

static META: PluginMeta = PluginMeta {
    id: call_timer::ID,
    name: "Call Timer",
    description: "Shows how long you have been in the current call next to Voice Connected in \
                  the voice panel. Works through the in-client layer (the call-timer hook).",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[],
    chat_commands: &[],
    settings: &[SettingSpec::bool(
        "seconds",
        "Count the seconds too (1:02:03 rather than 1 h 02 min).",
        true,
    )],
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Call {
    guild: Option<Snowflake>,
    channel: Snowflake,
    started: Timestamp,
}

pub struct CallTimer {
    seconds: bool,
    call: Option<Call>,
    interrupted: Option<Call>,
    reconnected: Option<Timestamp>,
}

impl Default for CallTimer {
    fn default() -> Self {
        Self {
            seconds: true,
            call: None,
            interrupted: None,
            reconnected: None,
        }
    }
}

impl CallTimer {
    fn joined(&mut self, guild: Option<Snowflake>, channel: Snowflake, now: Timestamp) {
        let resumable = self
            .interrupted
            .take()
            .filter(|_| self.is_reconnecting(now));

        let same = self
            .call
            .or(resumable)
            .filter(|call| call.channel == channel);

        self.call = Some(Call {
            guild: guild.or(same.and_then(|call| call.guild)),
            channel,
            started: same.map_or(now, |call| call.started),
        });
    }

    fn left(&mut self, now: Timestamp) {
        let ended = self.call.take();

        if self.is_reconnecting(now) {
            self.interrupted = ended.or(self.interrupted);
        }
    }

    fn is_reconnecting(&self, now: Timestamp) -> bool {
        self.reconnected
            .is_some_and(|at| now.unix_millis - at.unix_millis < RECONNECT_GRACE_MILLIS)
    }

    fn is_in(&self, guild: Option<Snowflake>) -> bool {
        self.call.is_some_and(|call| call.guild == guild)
    }

    fn voice_state(&mut self, context: HookContext<'_>, state: &Value) {
        let guild = Snowflake::field(state, "guild_id");
        let own_session = context.session.gateway_session.as_deref();
        let session = state.get("session_id").and_then(Value::as_str);

        if own_session.is_some() && session.is_some() && own_session != session {
            return;
        }

        match Snowflake::field(state, "channel_id") {
            Some(channel) => self.joined(guild, channel, context.now),
            None if self.is_in(guild) => self.left(context.now),
            None => {}
        }
    }

    fn voice_request(&mut self, now: Timestamp, request: &Value) {
        let guild = Snowflake::field(request, "guild_id");

        match (
            request.get("channel_id"),
            Snowflake::field(request, "channel_id"),
        ) {
            (_, Some(channel)) => self.joined(guild, channel, now),
            (Some(Value::Null), None) if guild.is_none() || self.is_in(guild) => self.left(now),
            _ => {}
        }
    }
}

impl Plugin for CallTimer {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn configure(&mut self, settings: &PluginSettings) {
        self.seconds = settings.bool("seconds");
    }

    fn wants_dispatch(&self, name: &str) -> bool {
        [VOICE_STATE_UPDATE, READY, RESUMED].contains(&name)
    }

    fn on_dispatch(&mut self, context: HookContext<'_>, event: &mut Dispatch) -> DispatchFlow {
        if !event.is(VOICE_STATE_UPDATE) {
            self.reconnected = Some(context.now);

            return DispatchFlow::Forward;
        }

        let is_own = Snowflake::field(&event.data, "user_id")
            .is_some_and(|user| context.session.is_self(user));

        if is_own {
            self.voice_state(context, &event.data);
        }

        DispatchFlow::Forward
    }

    fn wants_command(&self, op: Opcode) -> bool {
        op == Opcode::VOICE_STATE_UPDATE
    }

    fn on_command(&mut self, context: HookContext<'_>, command: &mut GatewayCommand) -> SendFlow {
        self.voice_request(context.now, &command.data);

        SendFlow::Forward
    }

    fn on_control(
        &mut self,
        _context: HookContext<'_>,
        name: &str,
        _input: &Value,
    ) -> Result<Value, ControlRefusal> {
        if name != call_timer::CALL {
            return Err(ControlRefusal::UnknownControl);
        }

        let answer = self.call.map(|call| {
            json!({
                "channel_id": call.channel.to_string(),
                "started_at": call.started.unix_millis,
                "seconds": self.seconds,
            })
        });

        Ok(answer.unwrap_or_default())
    }
}

#[cfg(test)]
mod tests {
    use vibecord_plugin_api::Session;

    use super::*;

    const OWN: &str = "100";
    const CHANNEL: &str = "200";
    const OTHER_CHANNEL: &str = "300";
    const GUILD: &str = "400";
    const OTHER_GUILD: &str = "500";

    fn session() -> Session {
        session_named(None)
    }

    fn session_named(id: Option<&str>) -> Session {
        let mut session = Session::default();

        session.observe(&Dispatch::new(
            READY,
            None,
            json!({ "session_id": id, "user": { "id": OWN } }),
        ));

        session
    }

    fn reconnect(plugin: &mut CallTimer, context: HookContext<'_>, how: &str) {
        let mut event = Dispatch::new(how, None, json!({}));

        plugin.on_dispatch(context, &mut event);
    }

    fn at(session: &Session, unix_millis: i64) -> HookContext<'_> {
        HookContext {
            session,
            now: Timestamp::from_unix_millis(unix_millis),
        }
    }

    fn voice_state(plugin: &mut CallTimer, context: HookContext<'_>, data: Value) {
        let mut event = Dispatch::new(VOICE_STATE_UPDATE, None, data);

        plugin.on_dispatch(context, &mut event);
    }

    fn command(plugin: &mut CallTimer, context: HookContext<'_>, data: Value) {
        let mut command = GatewayCommand {
            op: Opcode::VOICE_STATE_UPDATE,
            data,
        };

        plugin.on_command(context, &mut command);
    }

    fn started(plugin: &mut CallTimer, session: &Session) -> Option<i64> {
        plugin
            .on_control(at(session, 0), call_timer::CALL, &Value::Null)
            .ok()
            .and_then(|answer| answer.get("started_at").and_then(Value::as_i64))
    }

    #[test]
    fn joining_starts_the_timer_and_muting_keeps_it() {
        let session = session();
        let mut plugin = CallTimer::default();

        command(
            &mut plugin,
            at(&session, 1_000),
            json!({ "guild_id": null, "channel_id": CHANNEL, "self_mute": false }),
        );
        command(
            &mut plugin,
            at(&session, 5_000),
            json!({ "guild_id": null, "channel_id": CHANNEL, "self_mute": true }),
        );
        voice_state(
            &mut plugin,
            at(&session, 6_000),
            json!({ "user_id": OWN, "channel_id": CHANNEL }),
        );

        assert_eq!(started(&mut plugin, &session), Some(1_000));
    }

    #[test]
    fn moving_restarts_it_and_leaving_ends_it() {
        let session = session();
        let mut plugin = CallTimer::default();

        command(
            &mut plugin,
            at(&session, 1_000),
            json!({ "channel_id": CHANNEL }),
        );
        voice_state(
            &mut plugin,
            at(&session, 9_000),
            json!({ "user_id": OWN, "channel_id": OTHER_CHANNEL }),
        );

        assert_eq!(started(&mut plugin, &session), Some(9_000));

        command(
            &mut plugin,
            at(&session, 12_000),
            json!({ "channel_id": null }),
        );

        assert_eq!(started(&mut plugin, &session), None);
    }

    #[test]
    fn a_new_gateway_session_keeps_the_call_going() {
        let before = session_named(Some("before"));
        let after = session_named(Some("after"));
        let mut plugin = CallTimer::default();

        command(
            &mut plugin,
            at(&before, 1_000),
            json!({ "channel_id": CHANNEL }),
        );
        reconnect(&mut plugin, at(&after, 60_000), READY);

        assert_eq!(started(&mut plugin, &after), Some(1_000));

        voice_state(
            &mut plugin,
            at(&after, 61_000),
            json!({ "user_id": OWN, "session_id": "before", "channel_id": null }),
        );
        voice_state(
            &mut plugin,
            at(&after, 62_000),
            json!({ "user_id": OWN, "session_id": "after", "channel_id": CHANNEL }),
        );

        assert_eq!(started(&mut plugin, &after), Some(1_000));
    }

    #[test]
    fn a_call_dropped_and_rejoined_by_a_reconnect_keeps_its_start() {
        for how in [READY, RESUMED] {
            let session = session();
            let mut plugin = CallTimer::default();
            let join = json!({ "guild_id": GUILD, "channel_id": CHANNEL });
            let leave = json!({ "guild_id": null, "channel_id": null });

            command(&mut plugin, at(&session, 1_000), join.clone());
            reconnect(&mut plugin, at(&session, 600_000), how);
            command(&mut plugin, at(&session, 600_100), leave.clone());
            command(&mut plugin, at(&session, 600_200), leave.clone());

            assert_eq!(started(&mut plugin, &session), None);

            command(&mut plugin, at(&session, 601_000), join.clone());

            assert_eq!(started(&mut plugin, &session), Some(1_000));

            command(&mut plugin, at(&session, 900_000), leave);
            command(&mut plugin, at(&session, 901_000), join);

            assert_eq!(started(&mut plugin, &session), Some(901_000));
        }
    }

    #[test]
    fn leaving_the_previous_server_does_not_end_the_call_in_the_next() {
        let session = session();
        let mut plugin = CallTimer::default();

        command(
            &mut plugin,
            at(&session, 1_000),
            json!({ "guild_id": GUILD, "channel_id": CHANNEL }),
        );
        command(
            &mut plugin,
            at(&session, 5_000),
            json!({ "guild_id": OTHER_GUILD, "channel_id": OTHER_CHANNEL }),
        );
        command(
            &mut plugin,
            at(&session, 5_100),
            json!({ "guild_id": GUILD, "channel_id": null }),
        );
        voice_state(
            &mut plugin,
            at(&session, 5_200),
            json!({ "user_id": OWN, "guild_id": GUILD, "channel_id": null }),
        );
        voice_state(
            &mut plugin,
            at(&session, 5_300),
            json!({ "user_id": OWN, "guild_id": null, "channel_id": null }),
        );

        assert_eq!(started(&mut plugin, &session), Some(5_000));

        voice_state(
            &mut plugin,
            at(&session, 9_000),
            json!({ "user_id": OWN, "guild_id": OTHER_GUILD, "channel_id": null }),
        );

        assert_eq!(started(&mut plugin, &session), None);
    }

    #[test]
    fn other_users_and_other_sessions_leave_it_alone() {
        let session = session_named(Some("mine"));
        let mut plugin = CallTimer::default();

        command(
            &mut plugin,
            at(&session, 1_000),
            json!({ "channel_id": CHANNEL }),
        );
        voice_state(
            &mut plugin,
            at(&session, 2_000),
            json!({ "user_id": "999", "channel_id": null }),
        );

        for channel in [Value::Null, json!(OTHER_CHANNEL)] {
            voice_state(
                &mut plugin,
                at(&session, 3_000),
                json!({ "user_id": OWN, "session_id": "phone", "channel_id": channel }),
            );
        }

        assert_eq!(started(&mut plugin, &session), Some(1_000));
        assert_eq!(
            plugin.on_control(at(&session, 0), "other", &Value::Null),
            Err(ControlRefusal::UnknownControl)
        );
    }
}
