use serde_json::Value;
use vibecord_plugin_api::{GatewayCommand, HookContext, Opcode, Plugin, PluginMeta, SendFlow};

static META: PluginMeta = PluginMeta {
    id: "disable-cameras",
    name: "Disable Cameras",
    description: "Joins calls with your camera off, whatever Discord remembered.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[],
    chat_commands: &[],
    settings: &[],
};

pub struct DisableCameras;

impl Plugin for DisableCameras {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn wants_command(&self, op: Opcode) -> bool {
        op == Opcode::VOICE_STATE_UPDATE
    }

    fn on_command(&mut self, _context: HookContext<'_>, command: &mut GatewayCommand) -> SendFlow {
        if let Some(video) = command.data.get_mut("self_video") {
            *video = Value::Bool(false);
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

    fn run(data: Value) -> Value {
        let session = Session::default();
        let mut command = GatewayCommand {
            op: Opcode::VOICE_STATE_UPDATE,
            data,
        };

        DisableCameras.on_command(context(&session), &mut command);

        command.data
    }

    #[test]
    fn the_camera_is_off_and_nothing_else_changes() {
        let joined = run(json!({ "channel_id": "1", "self_video": true, "self_mute": true }));

        assert_eq!(
            joined,
            json!({ "channel_id": "1", "self_video": false, "self_mute": true })
        );
        assert_eq!(run(joined.clone()), joined);
        assert_eq!(
            run(json!({ "channel_id": null })),
            json!({ "channel_id": null })
        );
        assert!(!DisableCameras.wants_command(Opcode::PRESENCE_UPDATE));
    }
}
