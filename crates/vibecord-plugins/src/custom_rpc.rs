use serde_json::{Map, Value, json};
use vibecord_plugin_api::{
    Effect, GatewayCommand, HookContext, Opcode, Plugin, PluginMeta, PluginSettings, SendFlow,
    SettingSpec, Snowflake, Timestamp,
};

use crate::{
    activity_types,
    presence::{self, LastPresence},
};

const MAX_FIELD_CHARS: usize = 128;
const BUTTONS: [(&str, &str); 2] = [
    ("button_one_text", "button_one_url"),
    ("button_two_text", "button_two_url"),
];
const ASSETS: [&str; 4] = ["large_image", "large_text", "small_image", "small_text"];

static META: PluginMeta = PluginMeta {
    id: "custom-rpc",
    name: "Custom RPC",
    description: "Shows an activity of your own on your profile, such as Playing or Listening to whatever you name. It appears with the next presence update Discord sends, at the latest on the next launch.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[],
    chat_commands: &[],
    settings: &[
        SettingSpec::text(
            "name",
            "The activity's name, the part after Playing (empty shows nothing).",
            "",
        ),
        SettingSpec::choice(
            "activity_type",
            "How the activity is introduced.",
            "playing",
            activity_types::OPTIONS,
        ),
        SettingSpec::text(
            "application_id",
            "Id of a Discord application whose art assets the images name (optional).",
            "",
        ),
        SettingSpec::text("details", "First line under the name.", ""),
        SettingSpec::text("state", "Second line under the name.", ""),
        SettingSpec::text(
            "stream_url",
            "Twitch or YouTube link for the streaming type.",
            "",
        ),
        SettingSpec::bool(
            "show_elapsed",
            "Show how long the activity has been going, counted from when vibecord started it.",
            true,
        ),
        SettingSpec::text(
            "large_image",
            "Asset key of the application's large image.",
            "",
        ),
        SettingSpec::text("large_text", "Tooltip of the large image.", ""),
        SettingSpec::text(
            "small_image",
            "Asset key of the application's small image.",
            "",
        ),
        SettingSpec::text("small_text", "Tooltip of the small image.", ""),
        SettingSpec::text("button_one_text", "Label of the first button.", ""),
        SettingSpec::text("button_one_url", "Link the first button opens.", ""),
        SettingSpec::text("button_two_text", "Label of the second button.", ""),
        SettingSpec::text("button_two_url", "Link the second button opens.", ""),
    ],
};

#[derive(Default)]
pub struct CustomRpc {
    activity: Option<Map<String, Value>>,
    show_elapsed: bool,
    started_at: Option<Timestamp>,
    client_presence: LastPresence,
    effects: Vec<Effect>,
}

fn same_activity(one: Option<&Map<String, Value>>, other: Option<&Map<String, Value>>) -> bool {
    let identity = |activity: Option<&Map<String, Value>>| {
        activity.map(|activity| (activity.get("name").cloned(), activity.get("type").cloned()))
    };

    identity(one) == identity(other)
}

fn clipped(text: &str) -> Option<String> {
    let text = text.trim();

    (!text.is_empty()).then(|| text.chars().take(MAX_FIELD_CHARS).collect())
}

fn build_activity(settings: &PluginSettings) -> Option<Map<String, Value>> {
    let name = clipped(settings.text("name"))?;
    let kind = activity_types::CODES[settings.choice_index("activity_type")];

    let mut activity = Map::new();

    activity.insert("name".into(), name.into());
    activity.insert("type".into(), kind.into());

    if let Ok(application) = settings.text("application_id").trim().parse::<Snowflake>() {
        activity.insert("application_id".into(), application.json());
    }

    for key in ["details", "state"] {
        if let Some(text) = clipped(settings.text(key)) {
            activity.insert(key.into(), text.into());
        }
    }

    if kind == activity_types::STREAMING
        && let Some(url) = clipped(settings.text("stream_url"))
    {
        activity.insert("url".into(), url.into());
    }

    let assets: Map<String, Value> = ASSETS
        .iter()
        .filter_map(|key| Some(((*key).to_owned(), clipped(settings.text(key))?.into())))
        .collect();

    if !assets.is_empty() {
        activity.insert("assets".into(), Value::Object(assets));
    }

    let (labels, urls): (Vec<String>, Vec<String>) = BUTTONS
        .iter()
        .filter_map(|(text, url)| {
            Some((clipped(settings.text(text))?, clipped(settings.text(url))?))
        })
        .unzip();

    if !labels.is_empty() {
        activity.insert("buttons".into(), json!(labels));
        activity.insert("metadata".into(), json!({ "button_urls": urls }));
    }

    Some(activity)
}

impl CustomRpc {
    fn activity_at(&mut self, now: Timestamp) -> Option<Value> {
        let mut activity = self.activity.clone()?;

        if self.show_elapsed {
            let started_at = *self.started_at.get_or_insert(now);

            activity.insert(
                "timestamps".into(),
                json!({ "start": started_at.unix_millis }),
            );
        }

        Some(Value::Object(activity))
    }
}

impl Plugin for CustomRpc {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn configure(&mut self, settings: &PluginSettings) {
        let activity = build_activity(settings);
        let show_elapsed = settings.bool("show_elapsed");

        let changed = activity != self.activity || show_elapsed != self.show_elapsed;

        if !same_activity(activity.as_ref(), self.activity.as_ref()) {
            self.started_at = None;
        }

        self.activity = activity;
        self.show_elapsed = show_elapsed;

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

    fn on_command(&mut self, context: HookContext<'_>, command: &mut GatewayCommand) -> SendFlow {
        let Some(presence) = presence::of_command(command) else {
            return SendFlow::Forward;
        };

        self.client_presence.remember(presence);

        let Some(presence) = presence.as_object_mut() else {
            return SendFlow::Forward;
        };

        let Some(activity) = self.activity_at(context.now) else {
            return SendFlow::Forward;
        };

        let activities = presence
            .entry("activities")
            .or_insert_with(|| Value::Array(Vec::new()));

        if let Some(list) = activities.as_array_mut() {
            list.retain(|kept| {
                kept.get("name") != activity.get("name")
                    || kept.get("application_id") != activity.get("application_id")
            });
            list.push(activity);
        } else {
            *activities = Value::Array(vec![activity]);
        }

        SendFlow::Forward
    }
}

#[cfg(test)]
mod tests {
    use vibecord_plugin_api::Session;

    use super::*;
    use crate::testing::{NOW, configured, context, reconfigure};

    fn presence_update(plugin: &mut CustomRpc, data: Value) -> Value {
        let session = Session::default();
        let mut command = GatewayCommand {
            op: Opcode::PRESENCE_UPDATE,
            data,
        };

        plugin.on_command(context(&session), &mut command);

        command.data
    }

    #[test]
    fn nothing_is_added_without_a_name() {
        let mut plugin = configured(CustomRpc::default(), json!({}));
        let presence = json!({ "status": "online", "activities": [] });

        assert_eq!(presence_update(&mut plugin, presence.clone()), presence);
    }

    #[test]
    fn the_activity_joins_the_clients_own() {
        let mut plugin = configured(
            CustomRpc::default(),
            json!({
                "name": "Rust",
                "activity_type": "listening",
                "application_id": "123",
                "details": "compiling",
                "large_image": "logo",
                "button_one_text": "Site",
                "button_one_url": "https://example.com",
                "button_two_text": "no link",
            }),
        );

        assert!(plugin.wants_command(Opcode::IDENTIFY));

        let custom_status = json!({ "type": 4, "name": "Custom Status", "state": "hi" });
        let sent = presence_update(
            &mut plugin,
            json!({ "status": "dnd", "since": 0, "afk": false, "activities": [custom_status.clone()] }),
        );

        assert_eq!(sent["status"], json!("dnd"));
        assert_eq!(
            sent["activities"],
            json!([
                custom_status,
                {
                    "name": "Rust",
                    "type": 2,
                    "application_id": "123",
                    "details": "compiling",
                    "assets": { "large_image": "logo" },
                    "buttons": ["Site"],
                    "metadata": { "button_urls": ["https://example.com"] },
                    "timestamps": { "start": NOW.unix_millis },
                },
            ])
        );
    }

    #[test]
    fn a_presence_that_already_carries_the_activity_keeps_one() {
        let mut plugin = configured(CustomRpc::default(), json!({ "name": "Rust" }));

        let once = presence_update(&mut plugin, json!({ "status": "online", "activities": [] }));
        let again = presence_update(&mut plugin, once.clone());

        assert_eq!(again, once);
    }

    #[test]
    fn identify_carries_it_in_its_presence_and_the_start_holds() {
        let session = Session::default();
        let mut plugin = configured(
            CustomRpc::default(),
            json!({ "name": "Stream", "activity_type": "streaming", "stream_url": "https://twitch.tv/x" }),
        );
        let mut identify = GatewayCommand {
            op: Opcode::IDENTIFY,
            data: json!({ "token": "t", "presence": { "status": "online", "activities": [] } }),
        };

        plugin.on_command(context(&session), &mut identify);

        assert_eq!(
            identify.data["presence"]["activities"][0]["url"],
            json!("https://twitch.tv/x")
        );

        let later = HookContext {
            session: &session,
            now: Timestamp::from_unix_millis(NOW.unix_millis + 60_000),
        };
        let mut update = GatewayCommand {
            op: Opcode::PRESENCE_UPDATE,
            data: json!({ "status": "online" }),
        };

        plugin.on_command(later, &mut update);

        assert_eq!(
            update.data["activities"][0]["timestamps"]["start"],
            json!(NOW.unix_millis)
        );

        let mut bare = GatewayCommand {
            op: Opcode::IDENTIFY,
            data: json!({ "token": "t" }),
        };

        plugin.on_command(context(&session), &mut bare);

        assert_eq!(bare.data, json!({ "token": "t" }));
    }

    #[test]
    fn the_elapsed_time_survives_edits_that_keep_the_activity() {
        let session = Session::default();
        let mut plugin = configured(CustomRpc::default(), json!({ "name": "Rust" }));
        let at = |plugin: &mut CustomRpc, millis: i64| {
            let mut command = GatewayCommand {
                op: Opcode::PRESENCE_UPDATE,
                data: json!({ "status": "online", "activities": [] }),
            };
            let context = HookContext {
                session: &session,
                now: Timestamp::from_unix_millis(NOW.unix_millis + millis),
            };

            plugin.on_command(context, &mut command);

            command.data["activities"][0]["timestamps"]["start"].clone()
        };

        assert_eq!(at(&mut plugin, 0), json!(NOW.unix_millis));

        reconfigure(&mut plugin, json!({ "name": "Rust", "details": "Writing" }));

        assert!(matches!(
            plugin.take_effects().as_slice(),
            [Effect::Gateway(_)]
        ));
        assert_eq!(at(&mut plugin, 5_000), json!(NOW.unix_millis));

        reconfigure(&mut plugin, json!({ "name": "Zig" }));

        assert_eq!(at(&mut plugin, 9_000), json!(NOW.unix_millis + 9_000));
    }
}
