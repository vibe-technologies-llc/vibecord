use std::sync::Arc;

use parking_lot::Mutex;
use serde_json::json;
use vibecord_plugin_api::{
    ChatCommand, ChatOption, ChatOptionKind, CommandReply, FetchResponse, HookContext, Plugin,
    PluginSettings, SettingSpec,
};
use vibecord_surface::Surface;

use super::*;
use crate::HostedPlugin;

static ECHO: PluginMeta = PluginMeta {
    id: "echo",
    name: "Echo",
    description: "Answers message commands.",
    authors: &[],
    enabled_by_default: true,
    required: false,
    settings: &[
        SettingSpec::bool("loud", "Shout.", false),
        SettingSpec::integer("size", "Size.", 10, 1, 100),
    ],
    message_commands: &[MessageCommand {
        name: "Echo It",
        description: "Echoes the message.",
        icon: None,
    }],
    chat_commands: &[],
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
        index["application_commands"][0]["options"][0]["type"],
        json!(3)
    );
    assert!(
        index["application_commands"][0]["options"][0]
            .get("choices")
            .is_none()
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

    let events = app
        .respond(
            &Interaction::ChatCommand {
                origin: origin(),
                name: "vibecord".into(),
                options: vec![("plugin".into(), json!("echo"))],
            },
            None,
            &host,
            NOW,
        )
        .events;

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
    assert_eq!(message["nonce"], json!("n"));
    assert_eq!(message["channel_id"], json!("5"));
    assert_eq!(message["guild_id"], json!("6"));
    assert_eq!(message["author"]["bot"], json!(true));
    assert_eq!(message["timestamp"], json!("2025-12-10T20:53:20Z"));
    assert!(message["content"].as_str().unwrap().contains("## 🟢 Echo"));
}

#[test]
fn panel_buttons_change_and_save_settings() {
    let (app, host, recorder) = fixture();

    let events = app
        .respond(
            &Interaction::Component {
                origin: origin(),
                message_id: Snowflake(70),
                custom_id: "vibecord:flip:echo:loud".into(),
                values: Vec::new(),
            },
            None,
            &host,
            NOW,
        )
        .events;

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

    let events = app
        .respond(
            &Interaction::Component {
                origin: origin(),
                message_id: Snowflake(70),
                custom_id: "vibecord:edit:echo".into(),
                values: Vec::new(),
            },
            None,
            &host,
            NOW,
        )
        .events;

    assert_eq!(
        names(&events),
        vec!["INTERACTION_CREATE", "INTERACTION_MODAL_CREATE"]
    );

    let custom_id = events[1].data["custom_id"].as_str().unwrap().to_owned();

    assert_eq!(custom_id, "vibecord:save:echo:70");

    let events = app
        .respond(
            &Interaction::ModalSubmit {
                origin: origin(),
                custom_id: custom_id.clone(),
                fields: vec![("size".into(), "500".into())],
            },
            None,
            &host,
            NOW,
        )
        .events;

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
        App::message_to_fetch(&interaction, &host),
        Some((Snowflake(5), Snowflake(99)))
    );

    let events = app
        .respond(
            &interaction,
            Some(&json!({ "id": "99", "content": "hi" })),
            &host,
            NOW,
        )
        .events;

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

    let events = app.respond(&interaction, None, &host, NOW).events;

    assert!(
        events[2].data["content"]
            .as_str()
            .unwrap()
            .starts_with("No running plugin offers")
    );
}

static LOOKUP: PluginMeta = PluginMeta {
    id: "lookup",
    name: "Lookup",
    description: "Answers after fetching.",
    authors: &[],
    enabled_by_default: true,
    required: false,
    settings: &[],
    message_commands: &[],
    chat_commands: &[ChatCommand {
        name: "lookup",
        description: "Look something up.",
        options: &[
            ChatOption {
                name: "query",
                description: "What to look up.",
                kind: ChatOptionKind::Text,
                required: true,
            },
            ChatOption {
                name: "source",
                description: "Where to look.",
                kind: ChatOptionKind::Choice {
                    options: &["web", "discord"],
                },
                required: false,
            },
            ChatOption {
                name: "about",
                description: "Whom it is about.",
                kind: ChatOptionKind::User,
                required: false,
            },
        ],
    }],
};

struct Lookup;

impl Plugin for Lookup {
    fn meta(&self) -> &'static PluginMeta {
        &LOOKUP
    }

    fn on_chat_command(
        &mut self,
        _context: HookContext<'_>,
        invocation: &ChatInvocation<'_>,
    ) -> CommandReply {
        let query = invocation.text("query").unwrap_or_default();

        CommandReply::fetching(vec![
            Fetch::web(http::Method::GET, format!("https://example.com/?q={query}")).tagged("web"),
        ])
    }

    fn on_fetched(
        &mut self,
        _context: HookContext<'_>,
        invocation: Invocation<'_>,
        fetched: &[Fetched],
    ) -> CommandReply {
        match Fetched::tagged(fetched, "web").and_then(Fetched::response) {
            Some(response) if response.text() == Some("again") => {
                CommandReply::fetching(vec![Fetch::web(http::Method::GET, "https://example.com/")])
            }

            Some(response) => CommandReply::text(format!(
                "{} in {}: {}",
                invocation.command(),
                invocation.channel_id(),
                response.text().unwrap_or_default()
            )),
            None => CommandReply::text("failed"),
        }
    }
}

static HUSH: PluginMeta = PluginMeta {
    id: "hush",
    name: "Hush",
    description: "Acts without answering.",
    authors: &[],
    enabled_by_default: true,
    required: false,
    settings: &[],
    message_commands: &[
        MessageCommand {
            name: "Hush It",
            description: "Hides the message.",
            icon: None,
        },
        MessageCommand {
            name: "Hush Later",
            description: "Hides the message after a request.",
            icon: None,
        },
    ],
    chat_commands: &[ChatCommand {
        name: "hush",
        description: "Hides after a request.",
        options: &[],
    }],
};

struct Hush;

impl Plugin for Hush {
    fn meta(&self) -> &'static PluginMeta {
        &HUSH
    }

    fn on_message_command(
        &mut self,
        _context: HookContext<'_>,
        invocation: &MessageInvocation<'_>,
    ) -> CommandReply {
        if invocation.command == "Hush Later" {
            return CommandReply::fetching_quietly(vec![Fetch::web(
                http::Method::GET,
                "https://example.com/",
            )]);
        }

        CommandReply::quiet().with_dispatch(Dispatch::new(
            "MESSAGE_DELETE",
            None,
            json!({ "id": invocation.message_id.json() }),
        ))
    }

    fn on_chat_command(
        &mut self,
        _context: HookContext<'_>,
        _invocation: &ChatInvocation<'_>,
    ) -> CommandReply {
        CommandReply::fetching(vec![Fetch::web(http::Method::GET, "https://example.com/")])
    }

    fn on_fetched(
        &mut self,
        _context: HookContext<'_>,
        _invocation: Invocation<'_>,
        fetched: &[Fetched],
    ) -> CommandReply {
        match fetched[0].response().and_then(FetchResponse::text) {
            Some("fail") => CommandReply::text("It failed."),
            _ => CommandReply::quiet(),
        }
    }
}

fn hush_fixture() -> (App, PluginHost) {
    let host = PluginHost::new(vec![HostedPlugin {
        plugin: Box::new(Hush),
        settings: PluginSettings::defaults(HUSH.settings),
        enabled: true,
    }]);

    (App::new(Box::new(SessionOnlySettings)), host)
}

fn hush_it(nonce: Option<&str>) -> Interaction {
    hush("Hush It", nonce)
}

fn hush(command: &str, nonce: Option<&str>) -> Interaction {
    Interaction::MessageCommand {
        origin: Origin {
            nonce: nonce.map(str::to_owned),
            ..origin()
        },
        name: command.into(),
        target: Snowflake(99),
    }
}

#[test]
fn a_quiet_reply_retires_the_placeholder_and_leaves_no_message() {
    let (app, host) = hush_fixture();
    let target = json!({ "id": "99", "content": "hi" });

    let from_apps = app.respond(&hush_it(Some("n")), Some(&target), &host, NOW);
    let from_menu = app.respond(&hush_it(None), Some(&target), &host, NOW);

    assert_eq!(
        names(&from_apps.events),
        vec![
            "INTERACTION_CREATE",
            "INTERACTION_SUCCESS",
            "MESSAGE_CREATE",
            "MESSAGE_DELETE",
            "MESSAGE_DELETE"
        ]
    );
    assert_eq!(from_apps.events[2].data["nonce"], json!("n"));
    assert_eq!(
        from_apps.events[3].data["id"],
        from_apps.events[2].data["id"]
    );
    assert_eq!(from_apps.events[4].data["id"], json!("99"));
    assert_eq!(names(&from_menu.events), vec!["MESSAGE_DELETE"]);
    assert_eq!(from_menu.events[0].data["id"], json!("99"));
}

#[test]
fn a_quiet_answer_after_fetches_removes_the_loading_message() {
    let (app, host) = hush_fixture();
    let interaction = Interaction::ChatCommand {
        origin: origin(),
        name: "hush".into(),
        options: Vec::new(),
    };

    let answer = app.respond(&interaction, None, &host, NOW);

    let loading = answer.events[2].data["id"].clone();
    let mut pending = answer.pending.unwrap();

    let fetch = pending.take_fetches().remove(0);
    let done = app.resume(pending, vec![answered(fetch, "ok")], &host);

    assert_eq!(names(&done.events), vec!["MESSAGE_DELETE"]);
    assert_eq!(done.events[0].data["id"], loading);
    assert_eq!(done.events[0].data["channel_id"], json!("5"));
}

#[test]
fn a_quiet_fetch_shows_no_loading_message_and_still_reports_a_failure() {
    let (app, host) = hush_fixture();

    let run = |nonce, body| {
        let answer = app.respond(&hush("Hush Later", nonce), None, &host, NOW);

        let mut pending = answer.pending.unwrap();

        let fetch = pending.take_fetches().remove(0);
        let done = app.resume(pending, vec![answered(fetch, body)], &host);

        (answer.events, done.events)
    };

    let (from_menu, quiet) = run(None, "ok");
    let (from_apps, failed) = run(Some("n"), "fail");

    assert!(from_menu.is_empty());
    assert!(quiet.is_empty());
    assert_eq!(
        names(&from_apps),
        vec![
            "INTERACTION_CREATE",
            "INTERACTION_SUCCESS",
            "MESSAGE_CREATE",
            "MESSAGE_DELETE"
        ]
    );
    assert_eq!(names(&failed), vec!["MESSAGE_CREATE"]);
    assert_eq!(failed[0].data["content"], json!("It failed."));
    assert_eq!(failed[0].data.get("nonce"), None);
    assert_ne!(failed[0].data["id"], from_apps[2].data["id"]);
}

fn lookup_fixture() -> (App, PluginHost) {
    let host = PluginHost::new(vec![HostedPlugin {
        plugin: Box::new(Lookup),
        settings: PluginSettings::defaults(LOOKUP.settings),
        enabled: true,
    }]);

    (App::new(Box::new(SessionOnlySettings)), host)
}

fn lookup() -> Interaction {
    Interaction::ChatCommand {
        origin: origin(),
        name: "lookup".into(),
        options: vec![("query".into(), json!("cats"))],
    }
}

fn answered(fetch: Fetch, body: &str) -> Fetched {
    Fetched {
        fetch,
        result: Ok(FetchResponse {
            status: 200,
            content_type: Some("text/plain".into()),
            body: body.as_bytes().to_vec(),
        }),
    }
}

#[test]
fn chat_commands_are_listed_with_their_options() {
    let (app, host) = lookup_fixture();
    let mut index = json!({});

    app.extend_index(&mut index, &host);

    let command = &index["application_commands"][1];

    assert_eq!(command["name"], json!("lookup"));
    assert_eq!(command["type"], json!(1));
    assert_eq!(command["id"], json!((APPLICATION_ID.0 + 1_000).to_string()));
    assert_eq!(command["description"], json!("Look something up."));
    assert_eq!(command["options"][0]["type"], json!(3));
    assert_eq!(command["options"][0]["required"], json!(true));
    assert_eq!(
        command["options"][1]["choices"][1]["value"],
        json!("discord")
    );
    assert_eq!(command["options"][2]["type"], json!(6));

    host.set_enabled("lookup", false).unwrap();

    let mut index = json!({});

    app.extend_index(&mut index, &host);

    assert_eq!(index["application_commands"].as_array().unwrap().len(), 1);
}

#[test]
fn a_fetching_command_shows_loading_then_edits_in_the_answer() {
    let (app, host) = lookup_fixture();

    let answer = app.respond(&lookup(), None, &host, NOW);

    assert_eq!(
        names(&answer.events),
        vec![
            "INTERACTION_CREATE",
            "INTERACTION_SUCCESS",
            "MESSAGE_CREATE"
        ]
    );

    let loading = &answer.events[2].data;

    assert_eq!(loading["flags"], json!(64 | 128));
    assert_eq!(loading["content"], json!(""));
    assert_eq!(loading["type"], json!(20));

    let mut pending = answer.pending.unwrap();

    let fetches = pending.take_fetches();

    assert_eq!(
        fetches[0].target,
        vibecord_plugin_api::FetchTarget::Web {
            url: "https://example.com/?q=cats".into()
        }
    );

    let fetched = vec![answered(fetches[0].clone(), "purr")];
    let done = app.resume(pending, fetched, &host);

    assert!(done.pending.is_none());
    assert_eq!(names(&done.events), vec!["MESSAGE_UPDATE"]);
    assert_eq!(done.events[0].data["id"], loading["id"]);
    assert_eq!(done.events[0].data["flags"], json!(64));
    assert_eq!(done.events[0].data["content"], json!("lookup in 5: purr"));
}

#[test]
fn fetch_rounds_are_capped_and_a_stopped_plugin_still_answers() {
    let (app, host) = lookup_fixture();

    let mut pending = app.respond(&lookup(), None, &host, NOW).pending.unwrap();
    let mut rounds = 0;

    let last = loop {
        let fetch = pending.take_fetches().remove(0).tagged("web");
        let answer = app.resume(pending, vec![answered(fetch, "again")], &host);

        rounds += 1;

        match answer.pending {
            Some(next) => pending = next,
            None => break answer,
        }
    };

    assert_eq!(rounds, MAX_FETCH_ROUNDS);
    assert!(
        last.events[0].data["content"]
            .as_str()
            .unwrap()
            .contains("more than 4 rounds")
    );

    let mut pending = app.respond(&lookup(), None, &host, NOW).pending.unwrap();

    let fetch = pending.take_fetches().remove(0);

    host.set_enabled("lookup", false).unwrap();

    let stopped = app.resume(pending, vec![answered(fetch, "purr")], &host);

    assert_eq!(
        stopped.events[0].data["content"],
        json!("Lookup stopped before it could answer.")
    );
}

#[test]
fn unknown_chat_commands_answer_with_a_hint() {
    let (app, host) = lookup_fixture();

    host.set_enabled("lookup", false).unwrap();

    let answer = app.respond(&lookup(), None, &host, NOW);

    assert!(answer.pending.is_none());
    assert!(
        answer.events[2].data["content"]
            .as_str()
            .unwrap()
            .starts_with("No running plugin offers `/lookup`")
    );
}

fn builtin_fixture() -> (App, PluginHost) {
    let hosted = vibecord_plugins::builtin(&Surface::default())
        .into_iter()
        .map(|plugin| HostedPlugin {
            settings: PluginSettings::defaults(plugin.meta().settings),
            enabled: false,
            plugin,
        })
        .collect();

    (
        App::new(Box::new(SessionOnlySettings)),
        PluginHost::new(hosted),
    )
}

fn run_settings_command(app: &App, host: &PluginHost, query: Option<&str>) -> Value {
    let interaction = Interaction::ChatCommand {
        origin: origin(),
        name: "vibecord".into(),
        options: query
            .map(|query| ("plugin".into(), json!(query)))
            .into_iter()
            .collect(),
    };

    app.respond(&interaction, None, host, NOW).events[2]
        .data
        .clone()
}

fn use_component(app: &App, host: &PluginHost, custom_id: &str, values: &[&str]) -> Value {
    let interaction = Interaction::Component {
        origin: origin(),
        message_id: Snowflake(70),
        custom_id: custom_id.into(),
        values: values.iter().map(|value| (*value).to_owned()).collect(),
    };

    app.respond(&interaction, None, host, NOW).events[2]
        .data
        .clone()
}

fn components(message: &Value) -> impl Iterator<Item = &Value> {
    message["components"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|row| row["components"].as_array())
        .flatten()
}

fn component<'a>(message: &'a Value, custom_id: &str) -> Option<&'a Value> {
    components(message).find(|component| component["custom_id"] == custom_id)
}

fn offers(message: &Value, plugin: &str) -> bool {
    component(message, "vibecord:open")
        .and_then(|picker| picker["options"].as_array())
        .is_some_and(|options| options.iter().any(|option| option["value"] == plugin))
}

fn labelled(message: &Value, label: &str) -> String {
    components(message)
        .find(|component| component["label"] == label)
        .and_then(|component| component["custom_id"].as_str())
        .unwrap()
        .to_owned()
}

#[test]
fn the_last_plugin_is_found_and_turned_on_through_the_pages() {
    let (app, host) = builtin_fixture();
    let last = host.plugins().last().unwrap().meta;

    let mut page = run_settings_command(&app, &host, None);

    while !offers(&page, last.id) {
        let next = labelled(&page, "Next");

        assert_eq!(component(&page, &next).unwrap()["disabled"], json!(false));

        page = use_component(&app, &host, &next, &[]);
    }

    let view = use_component(&app, &host, "vibecord:open", &[last.id]);
    let on = use_component(&app, &host, &labelled(&view, "Turn on"), &[]);
    let back = use_component(&app, &host, &labelled(&on, "All plugins"), &[]);

    assert!(offers(&view, last.id));
    assert!(host.plugin(last.id).unwrap().enabled);
    assert!(offers(&back, last.id));
}

#[test]
fn the_last_plugin_is_found_and_turned_on_through_the_typed_option() {
    let (app, host) = builtin_fixture();
    let last = host.plugins().last().unwrap().meta;

    let view = run_settings_command(&app, &host, Some(&last.name.to_uppercase()));
    let on = use_component(&app, &host, &labelled(&view, "Turn on"), &[]);

    assert!(host.plugin(last.id).unwrap().enabled);
    assert!(on["content"].as_str().unwrap().contains(last.name));
}

#[test]
fn every_builtin_page_and_view_stays_within_discords_limits() {
    let (app, host) = builtin_fixture();
    let plugins = host.plugins();

    for page in 0..plugins.len().div_ceil(25) {
        let message = use_component(&app, &host, &format!("vibecord:page:{page}"), &[]);

        assert!(message["content"].as_str().unwrap().chars().count() <= MAX_CONTENT);
    }

    for state in &plugins {
        let message = use_component(&app, &host, "vibecord:open", &[state.meta.id]);

        assert!(message["components"].as_array().unwrap().len() <= 5);
        assert!(offers(&message, state.meta.id));
    }
}

#[test]
fn the_typed_option_narrows_to_one_plugin_or_says_why_not() {
    let (app, host) = builtin_fixture();

    let content = |query| {
        run_settings_command(&app, &host, Some(query))["content"]
            .as_str()
            .unwrap()
            .to_owned()
    };

    assert!(content("view-raw").starts_with("## ⚫ "));
    assert!(content("iew-ra").starts_with("## ⚫ "));
    assert!(content("e").contains("Several plugins match `e`: "));
    assert!(content("e").ends_with(" more. Type more of the name."));
    assert!(content("no such plugin").ends_with("> Nothing matches `no such plugin`."));
    assert!(content("  ").contains("Page 1 of "));
    assert!(content(&"`x".repeat(3000)).chars().count() <= MAX_CONTENT);
}
