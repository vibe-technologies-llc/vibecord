use serde_json::Value;
use vibecord_plugin_api::{
    GatewayCommand, HookContext, Opcode, Plugin, PluginMeta, PluginSettings, SendFlow, SettingSpec,
};

use crate::activity_types;

const CUSTOM_STATUS: u64 = 4;
const HIDDEN_KINDS: &str = "hidden_kinds";

static META: PluginMeta = PluginMeta {
    id: "ignore-activities",
    name: "Ignore Activities",
    description: "Keeps the activities you name, or whole kinds such as every game, off your status. Your custom status always stays.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[],
    chat_commands: &[],
    settings: &[
        SettingSpec::text(
            "names",
            "Activity names to hide, separated by commas (letter case ignored).",
            "",
        ),
        SettingSpec::list(
            HIDDEN_KINDS,
            "Kinds of activity to hide whatever their name, such as every game you play or what you listen to.",
            &[],
            activity_types::OPTIONS,
        ),
    ],
};

#[derive(Default)]
pub struct IgnoreActivities {
    names: Vec<String>,
    hidden_types: Vec<u64>,
}

impl IgnoreActivities {
    fn is_hidden(&self, activity: &Value) -> bool {
        let kind = activity.get("type").and_then(Value::as_u64).unwrap_or(0);

        if kind == CUSTOM_STATUS {
            return false;
        }

        let named = activity
            .get("name")
            .and_then(Value::as_str)
            .is_some_and(|name| self.names.contains(&name.trim().to_lowercase()));

        named || self.hidden_types.contains(&kind)
    }
}

impl Plugin for IgnoreActivities {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn configure(&mut self, settings: &PluginSettings) {
        self.names = settings
            .text("names")
            .split(',')
            .map(|name| name.trim().to_lowercase())
            .filter(|name| !name.is_empty())
            .collect();
        self.hidden_types = activity_types::OPTIONS
            .iter()
            .zip(activity_types::CODES)
            .filter(|((value, _), _)| settings.contains(HIDDEN_KINDS, value))
            .map(|(_, kind)| kind)
            .collect();
    }

    fn wants_command(&self, op: Opcode) -> bool {
        (!self.names.is_empty() || !self.hidden_types.is_empty())
            && (op == Opcode::IDENTIFY || op == Opcode::PRESENCE_UPDATE)
    }

    fn on_command(&mut self, _context: HookContext<'_>, command: &mut GatewayCommand) -> SendFlow {
        let presence = if command.op == Opcode::IDENTIFY {
            command.data.get_mut("presence")
        } else {
            Some(&mut command.data)
        };

        if let Some(activities) = presence
            .and_then(|presence| presence.get_mut("activities"))
            .and_then(Value::as_array_mut)
        {
            activities.retain(|activity| !self.is_hidden(activity));
        }

        SendFlow::Forward
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use vibecord_plugin_api::Session;

    use super::*;
    use crate::testing::{configured, context};

    fn activities() -> Value {
        json!([
            { "type": 4, "name": "Custom Status", "state": "hi" },
            { "type": 0, "name": "Secret Game" },
            { "type": 0, "name": "Other Game" },
            { "type": 2, "name": "Spotify" },
        ])
    }

    fn names(data: &Value) -> Vec<&str> {
        data.as_array()
            .unwrap()
            .iter()
            .map(|activity| activity["name"].as_str().unwrap())
            .collect()
    }

    #[test]
    fn named_activities_leave_the_presence() {
        let session = Session::default();
        let mut plugin = configured(
            IgnoreActivities::default(),
            json!({ "names": " secret game ,, nothing" }),
        );
        let mut update = GatewayCommand {
            op: Opcode::PRESENCE_UPDATE,
            data: json!({ "status": "online", "activities": activities() }),
        };

        assert!(plugin.wants_command(Opcode::PRESENCE_UPDATE));

        plugin.on_command(context(&session), &mut update);

        assert_eq!(
            names(&update.data["activities"]),
            ["Custom Status", "Other Game", "Spotify"]
        );
    }

    #[test]
    fn whole_kinds_leave_identify_but_custom_status_stays() {
        let session = Session::default();
        let mut plugin = configured(
            IgnoreActivities::default(),
            json!({ "hidden_kinds": ["playing", "listening"] }),
        );
        let mut identify = GatewayCommand {
            op: Opcode::IDENTIFY,
            data: json!({ "presence": { "activities": activities() } }),
        };

        plugin.on_command(context(&session), &mut identify);

        assert_eq!(
            names(&identify.data["presence"]["activities"]),
            ["Custom Status"]
        );
    }

    #[test]
    fn nothing_is_watched_until_something_is_hidden() {
        let plugin = configured(IgnoreActivities::default(), json!({}));

        assert!(!plugin.wants_command(Opcode::PRESENCE_UPDATE));
    }
}
