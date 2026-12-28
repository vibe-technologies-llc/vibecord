use serde_json::Value;
use vibecord_plugin_api::{
    Effect, GatewayCommand, HookContext, Opcode, Plugin, PluginMeta, PluginSettings, SendFlow,
    SettingSpec,
};

use crate::{
    activity_types,
    presence::{self, LastPresence},
};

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
    client_presence: LastPresence,
    effects: Vec<Effect>,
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
        let names: Vec<String> = settings
            .text("names")
            .split(',')
            .map(|name| name.trim().to_lowercase())
            .filter(|name| !name.is_empty())
            .collect();
        let hidden_types: Vec<u64> = activity_types::OPTIONS
            .iter()
            .zip(activity_types::CODES)
            .filter(|((value, _), _)| settings.contains(HIDDEN_KINDS, value))
            .map(|(_, kind)| kind)
            .collect();

        let changed = names != self.names || hidden_types != self.hidden_types;

        self.names = names;
        self.hidden_types = hidden_types;

        if changed && let Some(resend) = self.client_presence.resend() {
            self.effects.push(resend);
        }
    }

    fn take_effects(&mut self) -> Vec<Effect> {
        std::mem::take(&mut self.effects)
    }

    fn wants_command(&self, op: Opcode) -> bool {
        op == Opcode::IDENTIFY || op == Opcode::PRESENCE_UPDATE
    }

    fn on_command(&mut self, _context: HookContext<'_>, command: &mut GatewayCommand) -> SendFlow {
        let Some(presence) = presence::of_command(command) else {
            return SendFlow::Forward;
        };

        self.client_presence.remember(presence);

        if let Some(activities) = presence.get_mut("activities").and_then(Value::as_array_mut) {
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
    use crate::testing::{configured, context, queued, reconfigure};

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
    fn nothing_is_hidden_by_default() {
        let session = Session::default();
        let mut plugin = configured(IgnoreActivities::default(), json!({}));
        let mut command = GatewayCommand {
            op: Opcode::PRESENCE_UPDATE,
            data: json!({ "status": "online", "activities": activities() }),
        };

        plugin.on_command(context(&session), &mut command);

        assert_eq!(command.data["activities"], activities());
    }

    #[test]
    fn a_change_sends_the_client_presence_again() {
        let session = Session::default();
        let mut plugin = configured(IgnoreActivities::default(), json!({}));
        let mut command = GatewayCommand {
            op: Opcode::PRESENCE_UPDATE,
            data: json!({ "status": "online", "activities": activities() }),
        };

        plugin.on_command(context(&session), &mut command);

        assert!(plugin.take_effects().is_empty());

        reconfigure(&mut plugin, json!({ "hidden_kinds": ["playing"] }));

        let effects = queued(&mut plugin);

        assert_eq!(
            (effects.count, effects.gateway.len()),
            (1, 1),
            "expected one presence update, got {effects:?}"
        );
        assert_eq!(effects.gateway[0].data["activities"], activities());

        reconfigure(&mut plugin, json!({ "hidden_kinds": ["playing"] }));

        assert!(plugin.take_effects().is_empty());
    }
}
