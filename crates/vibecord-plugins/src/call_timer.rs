use serde_json::{Value, json};
use vibecord_plugin_api::{
    Dispatch, DispatchFlow, GatewayCommand, HookContext, Opcode, Plugin, PluginMeta,
    PluginSettings, SendFlow, SettingKind, SettingSpec, Snowflake, Timestamp,
};

pub const CALL_QUESTION: &str = "call";

const VOICE_STATE_UPDATE: &str = "VOICE_STATE_UPDATE";
const READY: &str = "READY";

static META: PluginMeta = PluginMeta {
    id: "call-timer",
    name: "Call Timer",
    description: "Shows how long you have been in the current call next to Voice Connected in \
                  the voice panel. Works through the in-client layer (the call-timer hook).",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[],
    chat_commands: &[],
    settings: &[SettingSpec {
        key: "seconds",
        description: "Count the seconds too (1:02:03 rather than 1 h 02 min).",
        kind: SettingKind::Bool { default: true },
    }],
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Call {
    channel: Snowflake,
    started: Timestamp,
}

pub struct CallTimer {
    seconds: bool,
    session_id: Option<String>,
    call: Option<Call>,
}

impl Default for CallTimer {
    fn default() -> Self {
        Self {
            seconds: true,
            session_id: None,
            call: None,
        }
    }
}

impl CallTimer {
    fn joined(&mut self, channel: Option<Snowflake>, now: Timestamp) {
        self.call = match (channel, self.call) {
            (None, _) => None,
            (Some(channel), Some(call)) if call.channel == channel => Some(call),
            (Some(channel), _) => Some(Call {
                channel,
                started: now,
            }),
        };
    }

    fn is_this_session(&self, state: &Value) -> bool {
        match (
            self.session_id.as_deref(),
            state.get("session_id").and_then(Value::as_str),
        ) {
            (Some(own), Some(theirs)) => own == theirs,
            _ => true,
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
        name == VOICE_STATE_UPDATE || name == READY
    }

    fn on_dispatch(&mut self, context: HookContext<'_>, event: &mut Dispatch) -> DispatchFlow {
        if event.is(READY) {
            self.session_id = event
                .data
                .get("session_id")
                .and_then(Value::as_str)
                .map(str::to_owned);

            return DispatchFlow::Forward;
        }

        let state = &event.data;

        let user = Snowflake::field(state, "user_id");

        if user.is_some_and(|user| context.session.is_self(user)) && self.is_this_session(state) {
            self.joined(Snowflake::field(state, "channel_id"), context.now);
        }

        DispatchFlow::Forward
    }

    fn wants_command(&self, op: Opcode) -> bool {
        op == Opcode::VOICE_STATE_UPDATE
    }

    fn on_command(&mut self, context: HookContext<'_>, command: &mut GatewayCommand) -> SendFlow {
        if command.data.get("channel_id").is_some() {
            self.joined(Snowflake::field(&command.data, "channel_id"), context.now);
        }

        SendFlow::Forward
    }

    fn on_query(&mut self, _context: HookContext<'_>, question: &str) -> Option<Value> {
        if question != CALL_QUESTION {
            return None;
        }

        self.call.map(|call| {
            json!({
                "channel_id": call.channel.to_string(),
                "started_at": call.started.unix_millis,
                "seconds": self.seconds,
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use vibecord_plugin_api::Session;

    use super::*;

    const OWN: &str = "100";
    const CHANNEL: &str = "200";
    const OTHER_CHANNEL: &str = "300";

    fn session() -> Session {
        let mut session = Session::default();

        session.observe(&Dispatch::new(
            "READY",
            None,
            json!({ "user": { "id": OWN } }),
        ));

        session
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
            .on_query(at(session, 0), CALL_QUESTION)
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
        let session = session();
        let mut plugin = CallTimer::default();

        command(
            &mut plugin,
            at(&session, 1_000),
            json!({ "channel_id": CHANNEL }),
        );

        let mut ready = Dispatch::new(READY, None, json!({ "session_id": "after-reconnect" }));

        plugin.on_dispatch(at(&session, 60_000), &mut ready);

        assert_eq!(started(&mut plugin, &session), Some(1_000));

        command(
            &mut plugin,
            at(&session, 61_000),
            json!({ "channel_id": CHANNEL, "self_mute": true }),
        );
        voice_state(
            &mut plugin,
            at(&session, 62_000),
            json!({ "user_id": OWN, "session_id": "after-reconnect", "channel_id": CHANNEL }),
        );

        assert_eq!(started(&mut plugin, &session), Some(1_000));
    }

    #[test]
    fn other_users_and_other_sessions_leave_it_alone() {
        let session = session();
        let mut plugin = CallTimer::default();

        let mut ready = Dispatch::new(READY, None, json!({ "session_id": "mine" }));

        plugin.on_dispatch(at(&session, 0), &mut ready);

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
        voice_state(
            &mut plugin,
            at(&session, 3_000),
            json!({ "user_id": OWN, "session_id": "phone", "channel_id": OTHER_CHANNEL }),
        );

        assert_eq!(started(&mut plugin, &session), Some(1_000));
        assert_eq!(plugin.on_query(at(&session, 0), "other"), None);
    }
}
