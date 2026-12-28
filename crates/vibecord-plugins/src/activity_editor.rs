use serde_json::{Map, Value, json};
use vibecord_plugin_api::{
    Effect, GatewayCommand, HookContext, Opcode, Plugin, PluginMeta, PluginSettings, SendFlow,
    SettingSpec,
};

use crate::{
    activity_types,
    presence::{self, LastPresence},
    terms,
};

const APPLICATIONS: &str = "applications";
const KIND: &str = "type";
const KEEP: &str = "keep";
const CUSTOM_STATUS: u64 = 4;
const TEXT_FIELDS: &[&str] = &["name", "details", "state"];
const IMAGE_FIELDS: &[&str] = &["large_image", "small_image"];
const KINDS: &[(&str, &str)] = &[
    (KEEP, "Keep it"),
    ("playing", "Playing"),
    ("streaming", "Streaming"),
    ("listening", "Listening"),
    ("watching", "Watching"),
    ("competing", "Competing"),
];

static META: PluginMeta = PluginMeta {
    id: "activity-editor",
    name: "Activity Editor",
    description: "Rewrites the type, name, text and pictures of the activities you list before others see them. Your custom status always stays.",
    authors: &["vibecord", "Equicord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[],
    chat_commands: &[],
    settings: &[
        SettingSpec::text(
            APPLICATIONS,
            "Activity names or application ids to edit, separated by commas (letter case ignored).",
            "",
        ),
        SettingSpec::choice(KIND, "The kind of activity to show it as.", KEEP, KINDS),
        SettingSpec::text("name", "Its new name (empty keeps the original).", ""),
        SettingSpec::text(
            "details",
            "Its new first line (empty keeps the original).",
            "",
        ),
        SettingSpec::text(
            "state",
            "Its new second line (empty keeps the original).",
            "",
        ),
        SettingSpec::text(
            "large_image",
            "Its new large picture, an asset id (empty keeps the original).",
            "",
        ),
        SettingSpec::text(
            "small_image",
            "Its new small picture, an asset id (empty keeps the original).",
            "",
        ),
    ],
};

#[derive(Default, PartialEq)]
struct Edit {
    applications: Vec<String>,
    kind: Option<u64>,
    texts: Vec<(&'static str, String)>,
    images: Vec<(&'static str, String)>,
}

#[derive(Default)]
pub struct ActivityEditor {
    edit: Edit,
    client_presence: LastPresence,
    effects: Vec<Effect>,
}

impl Edit {
    fn covers(&self, activity: &Value) -> bool {
        activity.get("type").and_then(Value::as_u64) != Some(CUSTOM_STATUS)
            && ["name", "application_id"]
                .iter()
                .filter_map(|key| activity.get(*key).and_then(Value::as_str))
                .any(|entry| self.applications.contains(&entry.trim().to_lowercase()))
    }

    fn apply(&self, activity: &mut Value) {
        let Some(activity) = activity.as_object_mut() else {
            return;
        };

        if let Some(kind) = self.kind {
            activity.insert("type".into(), json!(kind));
        }

        for (key, value) in &self.texts {
            activity.insert((*key).into(), json!(value));
        }

        if self.images.is_empty() {
            return;
        }

        if let Value::Object(assets) = activity
            .entry("assets")
            .or_insert_with(|| Value::Object(Map::new()))
        {
            for (key, value) in &self.images {
                assets.insert((*key).into(), json!(value));
            }
        }
    }
}

fn filled(settings: &PluginSettings, keys: &[&'static str]) -> Vec<(&'static str, String)> {
    keys.iter()
        .filter_map(|key| {
            let value = settings.text(key).trim();

            (!value.is_empty()).then(|| (*key, value.to_owned()))
        })
        .collect()
}

impl Plugin for ActivityEditor {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn configure(&mut self, settings: &PluginSettings) {
        let chosen = settings.text(KIND);
        let kind = activity_types::OPTIONS
            .iter()
            .zip(activity_types::CODES)
            .find_map(|((value, _), code)| (*value == chosen).then_some(code));
        let edit = Edit {
            applications: terms::words(settings.text(APPLICATIONS))
                .into_iter()
                .map(str::to_lowercase)
                .collect(),
            kind,
            texts: filled(settings, TEXT_FIELDS),
            images: filled(settings, IMAGE_FIELDS),
        };

        if edit == self.edit {
            return;
        }

        self.edit = edit;

        if let Some(resend) = self.client_presence.resend() {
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
            for activity in activities {
                if self.edit.covers(activity) {
                    self.edit.apply(activity);
                }
            }
        }

        SendFlow::Forward
    }
}

#[cfg(test)]
mod tests {
    use vibecord_plugin_api::Session;

    use super::*;
    use crate::testing::{configured, context, gateway, reconfigure};

    fn presence() -> Value {
        json!({ "activities": [
            { "type": 4, "name": "Custom Status", "state": "hi" },
            { "type": 0, "name": "Secret Game", "application_id": "111", "details": "Level 1" },
            { "type": 0, "name": "Other Game" },
        ] })
    }

    fn sent(plugin: &mut ActivityEditor, data: Value) -> Value {
        let session = Session::default();
        let mut command = GatewayCommand {
            op: Opcode::PRESENCE_UPDATE,
            data,
        };

        plugin.on_command(context(&session), &mut command);

        command.data["activities"].take()
    }

    #[test]
    fn listed_activities_are_rewritten_and_the_rest_left() {
        let mut plugin = configured(
            ActivityEditor::default(),
            json!({
                "applications": "111, custom status",
                "type": "watching",
                "name": "Films",
                "large_image": "42",
            }),
        );

        let activities = sent(&mut plugin, presence());

        assert_eq!(activities[0], presence()["activities"][0]);
        assert_eq!(
            activities[1],
            json!({
                "type": 3, "name": "Films", "application_id": "111", "details": "Level 1",
                "assets": { "large_image": "42" },
            })
        );
        assert_eq!(activities[2], presence()["activities"][2]);
    }

    #[test]
    fn nothing_changes_by_default_and_a_change_resends() {
        let mut plugin = configured(ActivityEditor::default(), json!({}));

        assert_eq!(sent(&mut plugin, presence()), presence()["activities"]);

        reconfigure(
            &mut plugin,
            json!({ "applications": "Other Game", "state": "Away" }),
        );

        let resent = gateway(&mut plugin);

        assert_eq!(resent[0].data, presence());
        assert_eq!(sent(&mut plugin, presence())[2]["state"], json!("Away"));
    }

    #[test]
    fn malformed_presences_pass() {
        let mut plugin = configured(ActivityEditor::default(), json!({ "applications": "x" }));

        assert_eq!(sent(&mut plugin, json!({ "activities": 3 })), json!(3));
        assert_eq!(sent(&mut plugin, json!({ "activities": [1] })), json!([1]));
    }
}
