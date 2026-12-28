use serde_json::Value;
use vibecord_plugin_api::{Dispatch, GatewayCommand, Opcode, Session};

use crate::presence;

const DND: &str = "dnd";
const UNKNOWN: &str = "unknown";
const EVERY_SESSION: &str = "all";

#[derive(Default)]
pub struct OwnStatus(Option<String>);

impl OwnStatus {
    pub fn wants_command(op: Opcode) -> bool {
        op == Opcode::IDENTIFY || op == Opcode::PRESENCE_UPDATE
    }

    pub fn wants_dispatch(name: &str) -> bool {
        matches!(name, "READY" | "SESSIONS_REPLACE")
    }

    pub fn is_dnd(&self) -> bool {
        self.0.as_deref() == Some(DND)
    }

    fn learn(&mut self, presence: &Value) {
        if let Some(status) = presence.get("status").and_then(Value::as_str)
            && status != UNKNOWN
        {
            self.0 = Some(status.to_owned());
        }
    }

    pub fn command(&mut self, command: &GatewayCommand) {
        if !Self::wants_command(command.op) {
            return;
        }

        let mut command = command.clone();

        if let Some(presence) = presence::of_command(&mut command) {
            self.learn(presence);
        }
    }

    pub fn dispatch(&mut self, session: &Session, event: &Dispatch) {
        let sessions = match event.name.as_str() {
            "READY" => event.data.get("sessions"),
            "SESSIONS_REPLACE" => Some(&event.data),
            _ => None,
        };
        let Some(sessions) = sessions.and_then(Value::as_array) else {
            return;
        };
        let with_id = |wanted: &str| {
            sessions
                .iter()
                .find(|entry| entry.get("session_id").and_then(Value::as_str) == Some(wanted))
        };

        let own = with_id(EVERY_SESSION)
            .or_else(|| session.gateway_session.as_deref().and_then(with_id))
            .or_else(|| sessions.first());

        if let Some(own) = own {
            self.learn(own);
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn the_status_follows_commands_and_the_session_list() {
        let session = Session {
            gateway_session: Some("mine".to_owned()),
            ..Session::default()
        };
        let mut status = OwnStatus::default();

        status.command(&GatewayCommand {
            op: Opcode::IDENTIFY,
            data: json!({ "presence": { "status": "dnd" } }),
        });

        assert!(status.is_dnd());

        status.command(&GatewayCommand {
            op: Opcode::PRESENCE_UPDATE,
            data: json!({ "status": "unknown" }),
        });

        assert!(status.is_dnd());

        status.dispatch(
            &session,
            &Dispatch::new(
                "SESSIONS_REPLACE",
                None,
                json!([{ "session_id": "other", "status": "dnd" }, { "session_id": "mine", "status": "online" }]),
            ),
        );

        assert!(!status.is_dnd());

        status.dispatch(
            &session,
            &Dispatch::new(
                "SESSIONS_REPLACE",
                None,
                json!([{ "session_id": "mine", "status": "online" }, { "session_id": "all", "status": "dnd" }]),
            ),
        );

        assert!(status.is_dnd());
    }
}
