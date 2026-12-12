use serde_json::Value;
use vibecord_plugin_api::{GatewayCommand, HookContext, Opcode, Plugin, PluginMeta, SendFlow};

const IDLE: &str = "idle";
const ONLINE: &str = "online";

static META: PluginMeta = PluginMeta {
    id: "custom-idle",
    name: "Custom Idle",
    description: "Stops Discord from turning your status to Idle when you step away; an Idle you pick yourself still works.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[],
    chat_commands: &[],
    settings: &[],
};

#[derive(Default)]
pub struct CustomIdle {
    chosen: Option<String>,
}

fn is_automatic_idle(presence: &Value) -> bool {
    presence.get("status").and_then(Value::as_str) == Some(IDLE)
        && presence.get("afk").and_then(Value::as_bool) == Some(true)
        && presence
            .get("since")
            .and_then(Value::as_u64)
            .is_some_and(|since| since > 0)
}

impl Plugin for CustomIdle {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn wants_command(&self, op: Opcode) -> bool {
        op == Opcode::IDENTIFY || op == Opcode::PRESENCE_UPDATE
    }

    fn on_command(&mut self, _context: HookContext<'_>, command: &mut GatewayCommand) -> SendFlow {
        let presence = if command.op == Opcode::IDENTIFY {
            command.data.get_mut("presence")
        } else {
            Some(&mut command.data)
        };

        let Some(presence) = presence else {
            return SendFlow::Forward;
        };

        if is_automatic_idle(presence) {
            let kept = self.chosen.clone().unwrap_or_else(|| ONLINE.to_owned());

            presence["status"] = Value::String(kept);
            presence["since"] = Value::from(0);
        } else if let Some(status) = presence.get("status").and_then(Value::as_str) {
            self.chosen = Some(status.to_owned());
        }

        SendFlow::Forward
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use vibecord_plugin_api::Session;

    use super::*;
    use crate::testing::context;

    fn send(plugin: &mut CustomIdle, data: Value) -> Value {
        let session = Session::default();
        let mut command = GatewayCommand {
            op: Opcode::PRESENCE_UPDATE,
            data,
        };

        plugin.on_command(context(&session), &mut command);

        command.data
    }

    #[test]
    fn stepping_away_keeps_the_chosen_status() {
        let mut plugin = CustomIdle::default();

        send(
            &mut plugin,
            json!({ "status": "dnd", "since": 0, "afk": false, "activities": [] }),
        );

        assert_eq!(
            send(
                &mut plugin,
                json!({ "status": "idle", "since": 1_765_400_000_000_u64, "afk": true, "activities": [] })
            ),
            json!({ "status": "dnd", "since": 0, "afk": true, "activities": [] })
        );
    }

    #[test]
    fn a_chosen_idle_stays_idle() {
        let mut plugin = CustomIdle::default();
        let chosen = json!({ "status": "idle", "since": 0, "afk": false });

        assert_eq!(send(&mut plugin, chosen.clone()), chosen);
        assert_eq!(
            send(
                &mut plugin,
                json!({ "status": "idle", "since": 5, "afk": true })
            )["status"],
            json!("idle")
        );
    }

    #[test]
    fn identify_counts_and_online_is_the_fallback() {
        let session = Session::default();
        let mut plugin = CustomIdle::default();

        assert_eq!(
            send(
                &mut plugin,
                json!({ "status": "idle", "since": 5, "afk": true })
            )["status"],
            json!("online")
        );

        let mut identify = GatewayCommand {
            op: Opcode::IDENTIFY,
            data: json!({ "presence": { "status": "invisible", "since": 0, "afk": false } }),
        };

        plugin.on_command(context(&session), &mut identify);

        assert_eq!(
            send(
                &mut plugin,
                json!({ "status": "idle", "since": 5, "afk": true })
            )["status"],
            json!("invisible")
        );
    }
}
