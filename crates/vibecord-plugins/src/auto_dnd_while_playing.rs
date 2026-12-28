use serde_json::{Value, json};
use vibecord_plugin_api::{
    GatewayCommand, HookContext, Opcode, Options, Plugin, PluginMeta, PluginSettings, SendFlow,
    SettingSpec,
};

use crate::presence;

const PLAYING: u64 = 0;
const ONLINE: &str = "online";
const LEAVE_ALONE: &str = "leave_alone";
const OWN_STATUSES: Options = &[
    (ONLINE, "Online"),
    ("idle", "Idle"),
    ("dnd", "Do Not Disturb"),
    ("invisible", "Invisible"),
];

static META: PluginMeta = PluginMeta {
    id: "auto-dnd-while-playing",
    name: "Auto DND While Playing",
    description: "Shows you as Do Not Disturb (or another status) to others while you play a game, and online again afterwards.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[],
    chat_commands: &[],
    settings: &[
        SettingSpec::choice(
            "status",
            "The status to show while playing.",
            "dnd",
            &[
                ("dnd", "Do Not Disturb"),
                ("idle", "Idle"),
                ("invisible", "Invisible"),
            ],
        ),
        SettingSpec::list(
            LEAVE_ALONE,
            "Statuses of your own that a game leaves as they are.",
            &["invisible"],
            OWN_STATUSES,
        ),
    ],
};

pub struct AutoDndWhilePlaying {
    status: String,
    leave_alone: Vec<String>,
    playing: bool,
}

impl Default for AutoDndWhilePlaying {
    fn default() -> Self {
        Self {
            status: "dnd".to_owned(),
            leave_alone: vec!["invisible".to_owned()],
            playing: false,
        }
    }
}

fn is_playing(presence: &Value) -> bool {
    presence
        .get("activities")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .any(|activity| activity.get("type").and_then(Value::as_u64) == Some(PLAYING))
}

impl Plugin for AutoDndWhilePlaying {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn configure(&mut self, settings: &PluginSettings) {
        self.status = settings.text("status").to_owned();
        self.leave_alone = settings.list(LEAVE_ALONE).to_vec();
    }

    fn wants_command(&self, op: Opcode) -> bool {
        op == Opcode::IDENTIFY || op == Opcode::PRESENCE_UPDATE
    }

    fn on_client_command(&mut self, command: &GatewayCommand) {
        if let Some(presence) = presence::from_command(command) {
            self.playing = is_playing(presence);
        }
    }

    fn on_command(&mut self, _context: HookContext<'_>, command: &mut GatewayCommand) -> SendFlow {
        if !self.playing {
            return SendFlow::Forward;
        }

        let Some(presence) = presence::of_command(command).filter(|presence| presence.is_object())
        else {
            return SendFlow::Forward;
        };

        let status = presence
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or(ONLINE);

        if !self.leave_alone.iter().any(|kept| kept == status) {
            presence["status"] = json!(self.status);
        }

        SendFlow::Forward
    }
}

#[cfg(test)]
mod tests {
    use vibecord_plugin_api::Session;

    use super::*;
    use crate::testing::{configured, context};

    fn send_client(plugin: &mut AutoDndWhilePlaying, op: Opcode, data: Value) -> Value {
        let session = Session::default();
        let mut command = GatewayCommand { op, data };

        plugin.on_client_command(&command);
        plugin.on_command(context(&session), &mut command);

        command.data
    }

    fn send_rewritten(plugin: &mut AutoDndWhilePlaying, op: Opcode, data: Value) -> Value {
        let session = Session::default();
        let mut command = GatewayCommand { op, data };

        plugin.on_command(context(&session), &mut command);

        command.data
    }

    fn presence(status: &str, kind: u64) -> Value {
        json!({ "status": status, "since": 0, "afk": false, "activities": [{ "type": kind, "name": "Game" }] })
    }

    fn empty_presence(status: &str) -> Value {
        json!({ "status": status, "since": 0, "afk": false, "activities": [] })
    }

    #[test]
    fn playing_shows_the_chosen_status_and_stopping_does_not() {
        let mut plugin = configured(AutoDndWhilePlaying::default(), json!({}));

        assert_eq!(
            send_client(&mut plugin, Opcode::PRESENCE_UPDATE, presence("online", 0))["status"],
            json!("dnd")
        );
        assert_eq!(
            send_client(&mut plugin, Opcode::PRESENCE_UPDATE, presence("online", 2))["status"],
            json!("online")
        );
        assert_eq!(
            send_client(
                &mut plugin,
                Opcode::PRESENCE_UPDATE,
                presence("invisible", 0)
            )["status"],
            json!("invisible")
        );
        assert_eq!(
            send_client(
                &mut plugin,
                Opcode::IDENTIFY,
                json!({ "token": "t", "presence": presence("idle", 0) })
            )["presence"]["status"],
            json!("dnd")
        );

        let mut idle = configured(
            AutoDndWhilePlaying::default(),
            json!({ "status": "idle", "leave_alone": ["dnd"] }),
        );

        assert_eq!(
            send_client(&mut idle, Opcode::PRESENCE_UPDATE, presence("invisible", 0))["status"],
            json!("idle")
        );
        assert_eq!(
            send_client(&mut idle, Opcode::PRESENCE_UPDATE, presence("dnd", 0))["status"],
            json!("dnd")
        );
    }

    #[test]
    fn plugin_edits_and_resends_do_not_change_the_client_verdict() {
        let mut plugin = configured(AutoDndWhilePlaying::default(), json!({}));

        assert_eq!(
            send_rewritten(&mut plugin, Opcode::PRESENCE_UPDATE, presence("online", 0))["status"],
            json!("online")
        );

        assert_eq!(
            send_client(&mut plugin, Opcode::PRESENCE_UPDATE, presence("online", 0))["status"],
            json!("dnd")
        );
        assert_eq!(
            send_rewritten(
                &mut plugin,
                Opcode::PRESENCE_UPDATE,
                empty_presence("online")
            )["status"],
            json!("dnd")
        );

        send_client(&mut plugin, Opcode::IDENTIFY, json!({ "token": "t" }));

        assert_eq!(
            send_rewritten(
                &mut plugin,
                Opcode::PRESENCE_UPDATE,
                empty_presence("online")
            )["status"],
            json!("dnd")
        );

        assert_eq!(
            send_client(
                &mut plugin,
                Opcode::PRESENCE_UPDATE,
                empty_presence("online")
            )["status"],
            json!("online")
        );
        assert_eq!(
            send_rewritten(&mut plugin, Opcode::PRESENCE_UPDATE, presence("online", 0))["status"],
            json!("online")
        );
    }
}
