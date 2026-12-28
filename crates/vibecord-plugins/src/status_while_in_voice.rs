use std::collections::HashSet;

use serde_json::{Value, json};
use vibecord_plugin_api::{
    Dispatch, DispatchFlow, Effect, GatewayCommand, HookContext, Opcode, Plugin, PluginMeta,
    PluginSettings, SendFlow, SettingSpec, Snowflake,
};

use crate::presence::{self, LastPresence};

const STATUS: &str = "status";
const INVISIBLE: &str = "invisible";

static META: PluginMeta = PluginMeta {
    id: "status-while-in-voice",
    name: "Status While In Voice",
    description: "Shows you as Do Not Disturb (or another status) while you are in a voice channel or call, and your own status again when you leave. Invisible stays invisible, and Auto DND While Playing wins while you play.",
    authors: &["vibecord", "Equicord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[],
    chat_commands: &[],
    settings: &[SettingSpec::choice(
        STATUS,
        "The status to show while in voice.",
        "dnd",
        &[
            ("dnd", "Do Not Disturb"),
            ("idle", "Idle"),
            ("online", "Online"),
            (INVISIBLE, "Invisible"),
        ],
    )],
};

#[derive(Default)]
pub struct StatusWhileInVoice {
    status: String,
    calls: HashSet<String>,
    client_presence: LastPresence,
    effects: Vec<Effect>,
}

impl StatusWhileInVoice {
    fn observe(&mut self, own: Snowflake, state: &Value) {
        if Snowflake::field(state, "user_id") != Some(own) {
            return;
        }

        let Some(session) = state.get("session_id").and_then(Value::as_str) else {
            return;
        };

        if Snowflake::field(state, "channel_id").is_some() {
            self.calls.insert(session.to_owned());
        } else {
            self.calls.remove(session);
        }
    }

    fn resend(&mut self) {
        if let Some(resend) = self.client_presence.resend() {
            self.effects.push(resend);
        }
    }
}

impl Plugin for StatusWhileInVoice {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn configure(&mut self, settings: &PluginSettings) {
        let status = settings.text(STATUS).to_owned();
        let changed = status != self.status;

        self.status = status;

        if changed && !self.calls.is_empty() {
            self.resend();
        }
    }

    fn take_effects(&mut self) -> Vec<Effect> {
        std::mem::take(&mut self.effects)
    }

    fn wants_dispatch(&self, name: &str) -> bool {
        matches!(name, "READY" | "VOICE_STATE_UPDATE")
    }

    fn on_dispatch(&mut self, context: HookContext<'_>, event: &mut Dispatch) -> DispatchFlow {
        let Some(own) = context.session.user_id else {
            return DispatchFlow::Forward;
        };
        let was_in_voice = !self.calls.is_empty();

        if event.name == "READY" {
            self.calls.clear();

            let guilds = event.data.get("guilds").and_then(Value::as_array);

            for guild in guilds.into_iter().flatten() {
                let states = guild.get("voice_states").and_then(Value::as_array);

                for state in states.into_iter().flatten() {
                    self.observe(own, state);
                }
            }
        } else {
            self.observe(own, &event.data);
        }

        if was_in_voice == self.calls.is_empty() {
            self.resend();
        }

        DispatchFlow::Forward
    }

    fn wants_command(&self, op: Opcode) -> bool {
        op == Opcode::IDENTIFY || op == Opcode::PRESENCE_UPDATE
    }

    fn on_command(&mut self, _context: HookContext<'_>, command: &mut GatewayCommand) -> SendFlow {
        let Some(presence) = presence::of_command(command) else {
            return SendFlow::Forward;
        };

        self.client_presence.remember(presence);

        let hidden = presence.get("status").and_then(Value::as_str) == Some(INVISIBLE);

        if !self.calls.is_empty() && !hidden && presence.is_object() {
            presence["status"] = json!(self.status);
        }

        SendFlow::Forward
    }
}

#[cfg(test)]
mod tests {
    use vibecord_plugin_api::Session;

    use super::*;
    use crate::{
        AutoDndWhilePlaying,
        testing::{configured, context, gateway},
    };

    fn session() -> Session {
        Session {
            user_id: Some(Snowflake(1)),
            ..Session::default()
        }
    }

    fn voice(user: &str, channel: Value) -> Dispatch {
        Dispatch::new(
            "VOICE_STATE_UPDATE",
            None,
            json!({ "user_id": user, "session_id": "s", "channel_id": channel }),
        )
    }

    fn command(plugin: &mut impl Plugin, data: Value) -> Value {
        let session = session();
        let mut command = GatewayCommand {
            op: Opcode::PRESENCE_UPDATE,
            data,
        };

        plugin.on_command(context(&session), &mut command);

        command.data
    }

    fn hear(plugin: &mut StatusWhileInVoice, mut event: Dispatch) {
        plugin.on_dispatch(context(&session()), &mut event);
    }

    fn online() -> Value {
        json!({ "status": "online", "activities": [] })
    }

    #[test]
    fn joining_sets_the_status_and_leaving_restores_it() {
        let mut plugin = configured(StatusWhileInVoice::default(), json!({}));

        assert_eq!(command(&mut plugin, online())["status"], json!("online"));

        hear(&mut plugin, voice("2", json!("9")));

        assert!(gateway(&mut plugin).is_empty());

        hear(&mut plugin, voice("1", json!("9")));

        let sent = gateway(&mut plugin);

        assert_eq!(
            command(&mut plugin, sent[0].data.clone())["status"],
            json!("dnd")
        );

        hear(&mut plugin, voice("1", json!(null)));

        let restored = gateway(&mut plugin);

        assert_eq!(restored[0].data, online());
    }

    #[test]
    fn the_chosen_status_applies_and_invisible_stays() {
        let mut plugin = configured(StatusWhileInVoice::default(), json!({ "status": "idle" }));

        hear(&mut plugin, voice("1", json!("9")));

        assert_eq!(command(&mut plugin, online())["status"], json!("idle"));
        assert_eq!(
            command(&mut plugin, json!({ "status": "invisible" }))["status"],
            json!("invisible")
        );
    }

    #[test]
    fn auto_dnd_wins_while_playing() {
        let mut voice_status =
            configured(StatusWhileInVoice::default(), json!({ "status": "idle" }));
        let mut playing = configured(AutoDndWhilePlaying::default(), json!({}));

        hear(&mut voice_status, voice("1", json!("9")));

        let client = GatewayCommand {
            op: Opcode::PRESENCE_UPDATE,
            data: json!({ "status": "online", "activities": [{ "type": 0, "name": "Game" }] }),
        };

        voice_status.on_client_command(&client);
        playing.on_client_command(&client);

        let presence = command(&mut voice_status, client.data);
        let presence = command(&mut playing, presence);

        assert_eq!(presence["status"], json!("dnd"));
    }
}
