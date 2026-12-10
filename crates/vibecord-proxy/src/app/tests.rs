use std::sync::Arc;

use parking_lot::Mutex;
use serde_json::json;
use vibecord_plugin_api::{CommandReply, HookContext, Plugin, PluginSettings, SettingSpec};

use super::*;
use crate::HostedPlugin;

static ECHO: PluginMeta = PluginMeta {
    id: "echo",
    name: "Echo",
    description: "Answers message commands.",
    authors: &[],
    enabled_by_default: true,
    settings: &[
        SettingSpec {
            key: "loud",
            description: "Shout.",
            kind: SettingKind::Bool { default: false },
        },
        SettingSpec {
            key: "size",
            description: "Size.",
            kind: SettingKind::Integer {
                default: 10,
                min: 1,
                max: 100,
            },
        },
    ],
    message_commands: &[MessageCommand {
        name: "Echo It",
        description: "Echoes the message.",
    }],
};

struct Echo;

impl Plugin for Echo {
    fn meta(&self) -> &'static PluginMeta {
        &ECHO
    }

    fn on_message_command(
        &mut self,
        _context: HookContext<'_>,
        invocation: &MessageInvocation<'_>,
    ) -> CommandReply {
        let content = invocation
            .message
            .and_then(|message| message["content"].as_str())
            .unwrap_or("gone");

        CommandReply::text(format!("echo: {content}")).with_dispatch(Dispatch::new(
            "MESSAGE_DELETE",
            None,
            json!({ "id": invocation.message_id.json() }),
        ))
    }
}

#[derive(Default)]
struct Recorder {
    saved: Mutex<Vec<String>>,
}

impl SettingsStore for Arc<Recorder> {
    fn save(&self, change: SettingsChange<'_>) -> Result<(), StoreError> {
        self.saved.lock().push(format!("{change:?}"));
        Ok(())
    }
}

const NOW: Timestamp = Timestamp::from_unix_millis(1_765_400_000_000);

fn fixture() -> (App, PluginHost, Arc<Recorder>) {
    let recorder = Arc::new(Recorder::default());
    let host = PluginHost::new(vec![HostedPlugin {
        plugin: Box::new(Echo),
        settings: PluginSettings::defaults(ECHO.settings),
        enabled: true,
    }]);

    (App::new(Box::new(Arc::clone(&recorder))), host, recorder)
}

fn origin() -> Origin {
    Origin {
        channel_id: Snowflake(5),
        guild_id: Some(Snowflake(6)),
        nonce: Some("n".into()),
    }
}

fn names(events: &[Dispatch]) -> Vec<&str> {
    events.iter().map(|event| event.name.as_str()).collect()
}

#[test]
fn command_index_gains_the_app_and_its_commands() {
    let (app, host, _) = fixture();
    let mut index =
        json!({ "applications": [{ "id": "1" }], "application_commands": [], "version": "9" });

    app.extend_index(&mut index, &host);

    assert_eq!(index["applications"][1]["id"], APPLICATION_ID.json());
    assert_eq!(index["application_commands"][0]["name"], json!("vibecord"));
    assert_eq!(
        index["application_commands"][0]["options"][0]["choices"][0]["value"],
        json!("echo")
    );
    assert_eq!(index["application_commands"][1]["name"], json!("Echo It"));
    assert_eq!(index["application_commands"][1]["type"], json!(3));
    assert!(
        index["application_commands"][1]
            .get("description")
            .is_none()
    );
    assert_eq!(index["version"], json!("9"));

    host.set_enabled("echo", false).unwrap();

    let mut index = json!({});

    app.extend_index(&mut index, &host);

    assert_eq!(index["application_commands"].as_array().unwrap().len(), 1);
}

#[test]
fn settings_command_opens_an_ephemeral_panel() {
    let (app, host, _) = fixture();

    let events = app.respond(
        &Interaction::ChatCommand {
            origin: origin(),
            name: "vibecord".into(),
            options: vec![("plugin".into(), json!("echo"))],
        },
        None,
        &host,
        NOW,
    );

    assert_eq!(
        names(&events),
        vec![
            "INTERACTION_CREATE",
            "INTERACTION_SUCCESS",
            "MESSAGE_CREATE"
        ]
    );
    assert_eq!(events[0].data["nonce"], json!("n"));

    let message = &events[2].data;

    assert_eq!(message["flags"], json!(64));
    assert_eq!(message["channel_id"], json!("5"));
    assert_eq!(message["guild_id"], json!("6"));
    assert_eq!(message["author"]["bot"], json!(true));
    assert_eq!(message["timestamp"], json!("2025-12-10T20:53:20Z"));
    assert!(message["content"].as_str().unwrap().contains("## 🟢 Echo"));
}

#[test]
fn panel_buttons_change_and_save_settings() {
    let (app, host, recorder) = fixture();

    let events = app.respond(
        &Interaction::Component {
            origin: origin(),
            message_id: Snowflake(70),
            custom_id: "vibecord:flip:echo:loud".into(),
            values: Vec::new(),
        },
        None,
        &host,
        NOW,
    );

    assert_eq!(
        names(&events),
        vec![
            "INTERACTION_CREATE",
            "INTERACTION_SUCCESS",
            "MESSAGE_UPDATE"
        ]
    );
    assert_eq!(events[2].data["id"], json!("70"));
    assert!(host.plugin("echo").unwrap().settings.bool("loud"));
    assert!(
        events[2].data["content"]
            .as_str()
            .unwrap()
            .ends_with("> Saved.")
    );

    app.respond(
        &Interaction::Component {
            origin: origin(),
            message_id: Snowflake(70),
            custom_id: "vibecord:enable:echo:off".into(),
            values: Vec::new(),
        },
        None,
        &host,
        NOW,
    );

    assert!(!host.plugin("echo").unwrap().enabled);
    assert_eq!(
        *recorder.saved.lock(),
        vec![
            r#"Value { plugin: "echo", key: "loud", value: Bool(true) }"#,
            r#"Enabled { plugin: "echo", enabled: false }"#,
        ]
    );
}

#[test]
fn edit_values_round_trips_through_a_modal() {
    let (app, host, recorder) = fixture();

    let events = app.respond(
        &Interaction::Component {
            origin: origin(),
            message_id: Snowflake(70),
            custom_id: "vibecord:edit:echo".into(),
            values: Vec::new(),
        },
        None,
        &host,
        NOW,
    );

    assert_eq!(
        names(&events),
        vec!["INTERACTION_CREATE", "INTERACTION_MODAL_CREATE"]
    );

    let custom_id = events[1].data["custom_id"].as_str().unwrap().to_owned();

    assert_eq!(custom_id, "vibecord:save:echo:70");

    let events = app.respond(
        &Interaction::ModalSubmit {
            origin: origin(),
            custom_id: custom_id.clone(),
            fields: vec![("size".into(), "500".into())],
        },
        None,
        &host,
        NOW,
    );

    assert_eq!(events[2].data["id"], json!("70"));
    assert!(
        events[2].data["content"]
            .as_str()
            .unwrap()
            .contains("outside 1..=100")
    );
    assert_eq!(host.plugin("echo").unwrap().settings.integer("size"), 10);

    app.respond(
        &Interaction::ModalSubmit {
            origin: origin(),
            custom_id,
            fields: vec![("size".into(), "42".into())],
        },
        None,
        &host,
        NOW,
    );

    assert_eq!(host.plugin("echo").unwrap().settings.integer("size"), 42);
    assert_eq!(
        *recorder.saved.lock(),
        vec![r#"Value { plugin: "echo", key: "size", value: Integer(42) }"#]
    );
}

#[test]
fn message_commands_reach_their_plugin() {
    let (app, host, _) = fixture();
    let interaction = Interaction::MessageCommand {
        origin: origin(),
        name: "Echo It".into(),
        target: Snowflake(99),
    };

    assert_eq!(
        App::message_target(&interaction),
        Some((Snowflake(5), Snowflake(99)))
    );

    let events = app.respond(
        &interaction,
        Some(&json!({ "id": "99", "content": "hi" })),
        &host,
        NOW,
    );

    assert_eq!(
        names(&events),
        vec![
            "INTERACTION_CREATE",
            "INTERACTION_SUCCESS",
            "MESSAGE_CREATE",
            "MESSAGE_DELETE"
        ]
    );
    assert_eq!(events[2].data["content"], json!("echo: hi"));
    assert_eq!(events[2].data["type"], json!(23));
    assert_eq!(events[3].data["id"], json!("99"));

    host.set_enabled("echo", false).unwrap();

    let events = app.respond(&interaction, None, &host, NOW);

    assert!(
        events[2].data["content"]
            .as_str()
            .unwrap()
            .starts_with("No running plugin offers")
    );
}
