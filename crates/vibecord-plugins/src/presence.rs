use serde_json::Value;
use vibecord_plugin_api::{Effect, GatewayCommand, Opcode};

pub fn from_command(command: &GatewayCommand) -> Option<&Value> {
    let presence = if command.op == Opcode::IDENTIFY {
        command.data.get("presence")?
    } else {
        &command.data
    };

    presence.is_object().then_some(presence)
}

pub fn of_command(command: &mut GatewayCommand) -> Option<&mut Value> {
    if command.op == Opcode::IDENTIFY {
        command.data.get_mut("presence")
    } else {
        Some(&mut command.data)
    }
}

#[derive(Default)]
pub struct LastPresence(Option<Value>);

impl LastPresence {
    pub fn remember(&mut self, presence: &Value) {
        if presence.is_object() {
            self.0 = Some(presence.clone());
        }
    }

    pub fn resend(&self) -> Option<Effect> {
        let presence = self.0.clone()?;

        Some(Effect::Gateway(GatewayCommand {
            op: Opcode::PRESENCE_UPDATE,
            data: presence,
        }))
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::testing::Queued;

    #[test]
    fn the_last_presence_is_sent_again_as_an_update() {
        let mut last = LastPresence::default();

        assert!(last.resend().is_none());

        let mut identify = GatewayCommand {
            op: Opcode::IDENTIFY,
            data: json!({ "token": "t", "presence": { "status": "online", "activities": [] } }),
        };

        last.remember(of_command(&mut identify).unwrap());

        let command = Queued::of(last.resend())
            .gateway
            .pop()
            .expect("a presence update");

        assert_eq!(command.op, Opcode::PRESENCE_UPDATE);
        assert_eq!(
            command.data,
            json!({ "status": "online", "activities": [] })
        );
    }
}
