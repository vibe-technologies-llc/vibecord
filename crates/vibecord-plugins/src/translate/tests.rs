use http::Method;
use serde_json::{Value, json};
use vibecord_plugin_api::{
    CommandReply, Fetch, FetchError, FetchResponse, FetchTarget, HookContext, Invocation,
    MessageInvocation, Plugin, RawBody, RequestFlow, RestRequest, RestResponse, Session, Snowflake,
};

use super::{service::FORM_TYPE, *};
use crate::{
    message_logger::MessageLogger,
    testing::{configured, context, head, request},
};

const ME: u64 = 7;
const SOMEONE: u64 = 8;

fn session() -> Session {
    Session {
        user_id: Some(Snowflake(ME)),
        ..Session::default()
    }
}

fn message(author: u64, text: &str) -> Value {
    json!({ "id": "1", "content": text, "author": { "id": author.to_string() } })
}

fn invocation<'a>(command: &'a str, message: Option<&'a Value>) -> MessageInvocation<'a> {
    MessageInvocation {
        command,
        message_id: Snowflake(1),
        channel_id: Snowflake(2),
        guild_id: Some(Snowflake(3)),
        message,
    }
}

fn answered(fetch: Fetch, status: u16, body: &Value) -> Fetched {
    Fetched {
        fetch,
        result: Ok(FetchResponse {
            status,
            content_type: Some("application/json".into()),
            body: body.to_string().into_bytes(),
        }),
    }
}

fn german() -> Value {
    json!([
        [
            ["Hello world. ", "Hallo Welt. ", null],
            ["How are you?", "Wie geht's?", null]
        ],
        null,
        "de"
    ])
}

fn translate(
    plugin: &mut Translate,
    context: HookContext<'_>,
    message: &Value,
    answer: &Value,
) -> CommandReply {
    let fetch = plugin
        .on_message_command(context, &invocation(TRANSLATE, Some(message)))
        .fetches
        .remove(0);

    plugin.on_fetched(
        context,
        Invocation::Message(invocation(TRANSLATE, Some(message))),
        &[answered(fetch, 200, answer)],
    )
}

fn drawn(plugin: &mut dyn Plugin, context: HookContext<'_>, original: &CommandReply) -> Value {
    let mut update = original.redraws[0].clone();

    assert_eq!(update.name, "MESSAGE_UPDATE");
    assert_eq!(
        plugin.on_dispatch(context, &mut update),
        DispatchFlow::Forward
    );

    update.data
}

#[test]
fn the_text_is_posted_as_a_form_so_long_messages_fit() {
    let session = session();
    let message = message(SOMEONE, "¿Dónde está? a&b");
    let mut plugin = configured(Translate::default(), json!({ "target_language": "de" }));

    let reply =
        plugin.on_message_command(context(&session), &invocation(TRANSLATE, Some(&message)));

    assert!(reply.content.is_empty());
    assert_eq!(reply.fetches[0].method, Method::POST);
    assert_eq!(
        reply.fetches[0].target,
        FetchTarget::Web {
            url:
                "https://translate.googleapis.com/translate_a/single?client=gtx&sl=auto&tl=de&dt=t"
                    .into()
        }
    );
    assert_eq!(
        reply.fetches[0].raw,
        Some(RawBody {
            content_type: FORM_TYPE.into(),
            data: b"q=%C2%BFD%C3%B3nde%20est%C3%A1%3F%20a%26b".to_vec(),
        })
    );
}

#[test]
fn the_translation_shows_under_the_message_until_hidden() {
    let session = session();
    let original = message(SOMEONE, "Hallo Welt. Wie geht's?");
    let mut plugin = configured(Translate::default(), json!({}));

    assert_eq!(plugin.menu_commands(Snowflake(1)), [TRANSLATE]);

    let reply = translate(&mut plugin, context(&session), &original, &german());

    let update = drawn(&mut plugin, context(&session), &reply);

    assert!(reply.content.is_empty());
    assert_eq!(reply.redraws[0].data["content"], "Hallo Welt. Wie geht's?");
    assert_eq!(
        update["content"],
        "Hallo Welt. Wie geht's?\n> Hello world. How are you?\n-# Translated from German"
    );
    assert_eq!(update["channel_id"], "2");
    assert_eq!(update["guild_id"], "3");
    assert_eq!(plugin.menu_commands(Snowflake(1)), [HIDE]);

    let mut later = Dispatch::new("MESSAGE_UPDATE", None, original.clone());

    plugin.on_dispatch(context(&session), &mut later);

    assert_eq!(later.data["content"], update["content"]);

    let mut page = RestResponse {
        status: 200,
        body: Some(json!([original.clone()])),
    };
    let messages = head(Method::GET, "/api/v9/channels/2/messages");

    assert!(plugin.wants_response(&messages));

    plugin.on_response(context(&session), &messages, &mut page);

    assert_eq!(page.body.unwrap()[0]["content"], later.data["content"]);

    let hidden = plugin.on_message_command(context(&session), &invocation(HIDE, Some(&original)));

    assert_eq!(
        drawn(&mut plugin, context(&session), &hidden)["content"],
        "Hallo Welt. Wie geht's?"
    );
    assert_eq!(plugin.menu_commands(Snowflake(1)), [TRANSLATE]);
    assert!(!plugin.wants_dispatch("MESSAGE_UPDATE"));
}

#[test]
fn an_edit_drops_the_translation() {
    let session = session();
    let mut plugin = configured(Translate::default(), json!({}));

    translate(
        &mut plugin,
        context(&session),
        &message(SOMEONE, "Hallo"),
        &german(),
    );

    let mut edited = message(SOMEONE, "Tschüss");

    edited["edited_timestamp"] = json!("2026-12-18T14:00:00.000000+00:00");

    let mut edit = Dispatch::new("MESSAGE_UPDATE", None, edited);

    plugin.on_dispatch(context(&session), &mut edit);

    assert_eq!(edit.data["content"], "Tschüss");
    assert_eq!(plugin.menu_commands(Snowflake(1)), [TRANSLATE]);
}

#[test]
fn own_messages_keep_their_content_and_carry_the_translation_as_an_embed() {
    let session = session();
    let mut own = message(ME, "Hallo Welt");

    own["embeds"] = json!([]);
    own["flags"] = json!(SUPPRESS_EMBEDS);

    let mut plugin = configured(Translate::default(), json!({}));

    let reply = translate(&mut plugin, context(&session), &own, &german());
    let update = drawn(&mut plugin, context(&session), &reply);

    assert!(reply.content.is_empty());
    assert!(reply.quiet);
    assert_eq!(update["content"], "Hallo Welt");
    assert_eq!(update["flags"], 0);
    assert_eq!(
        update["embeds"],
        json!([{
            "type": "rich",
            "description": "Hello world. How are you?",
            "footer": { "text": "Translated from German" },
        }])
    );

    let mut later = Dispatch::new("MESSAGE_UPDATE", None, own.clone());

    plugin.on_dispatch(context(&session), &mut later);
    plugin.on_dispatch(context(&session), &mut later);

    assert_eq!(later.data["embeds"], update["embeds"]);

    let hidden = plugin.on_message_command(context(&session), &invocation(HIDE, Some(&own)));

    assert_eq!(
        drawn(&mut plugin, context(&session), &hidden)["embeds"],
        json!([])
    );
}

#[test]
fn a_message_says_under_itself_that_it_is_being_translated() {
    let session = session();
    let original = message(SOMEONE, "Hallo");
    let mut plugin = configured(Translate::default(), json!({}));

    let reply =
        plugin.on_message_command(context(&session), &invocation(TRANSLATE, Some(&original)));

    assert!(reply.quiet);
    assert_eq!(
        drawn(&mut plugin, context(&session), &reply)["content"],
        "Hallo\n-# Translating…"
    );
}

#[test]
fn a_translation_hidden_before_it_arrives_stays_hidden() {
    let session = session();
    let original = message(SOMEONE, "Hallo");
    let mut plugin = configured(Translate::default(), json!({}));

    let fetch = plugin
        .on_message_command(context(&session), &invocation(TRANSLATE, Some(&original)))
        .fetches
        .remove(0);

    plugin.on_message_command(context(&session), &invocation(HIDE, Some(&original)));

    let late = plugin.on_fetched(
        context(&session),
        Invocation::Message(invocation(TRANSLATE, Some(&original))),
        &[answered(fetch, 200, &german())],
    );

    assert_eq!(late, CommandReply::quiet());
    assert_eq!(plugin.menu_commands(Snowflake(1)), [TRANSLATE]);
}

#[test]
fn a_message_already_in_the_language_says_so_under_itself() {
    let session = session();
    let mut plugin = configured(Translate::default(), json!({}));

    let reply = translate(
        &mut plugin,
        context(&session),
        &message(SOMEONE, "hello"),
        &json!([[["hello", "hello", null]], null, "en"]),
    );

    assert!(reply.content.is_empty());
    assert_eq!(
        drawn(&mut plugin, context(&session), &reply)["content"],
        "hello\n-# Already in English"
    );
    assert_eq!(plugin.menu_commands(Snowflake(1)), [TRANSLATE, HIDE]);
}

#[test]
fn failures_show_under_the_message() {
    let session = session();
    let original = message(SOMEONE, "hola");
    let mut plugin = configured(Translate::default(), json!({}));

    let mut failed = |result: Result<FetchResponse, FetchError>| {
        let fetch = plugin
            .on_message_command(context(&session), &invocation(TRANSLATE, Some(&original)))
            .fetches
            .remove(0);
        let reply = plugin.on_fetched(
            context(&session),
            Invocation::Message(invocation(TRANSLATE, Some(&original))),
            &[Fetched { fetch, result }],
        );

        assert!(reply.content.is_empty());

        drawn(&mut plugin, context(&session), &reply)["content"].clone()
    };
    let status = |status| {
        Ok(FetchResponse {
            status,
            content_type: None,
            body: b"{}".to_vec(),
        })
    };

    let limited = failed(status(429));
    let refused = failed(status(400));
    let unreachable = failed(Err(FetchError::TimedOut {
        host: "translate.googleapis.com".into(),
    }));

    assert_eq!(
        limited,
        "hola\n-# Google Translate is turning requests from this machine away for now; try again in a few minutes."
    );
    assert_eq!(
        refused,
        "hola\n-# Google Translate refused the request (HTTP 400)."
    );
    assert_eq!(
        unreachable,
        "hola\n-# Translating failed: translate.googleapis.com did not answer in time."
    );
}

#[test]
fn what_cannot_be_translated_is_explained() {
    let session = session();
    let original = message(SOMEONE, "hola");
    let mut plugin = configured(Translate::default(), json!({}));
    let mut bad_target = configured(Translate::default(), json!({ "target_language": "e n" }));

    let gone = plugin.on_message_command(context(&session), &invocation(TRANSLATE, None));
    let empty = plugin.on_message_command(
        context(&session),
        &invocation(TRANSLATE, Some(&message(SOMEONE, ""))),
    );
    let refused =
        bad_target.on_message_command(context(&session), &invocation(TRANSLATE, Some(&original)));

    assert_eq!(gone.content, UNAVAILABLE);
    assert_eq!(
        drawn(&mut plugin, context(&session), &empty)["content"],
        "-# This message has no text to translate."
    );
    assert!(refused.fetches.is_empty());
    assert_eq!(
        drawn(&mut bad_target, context(&session), &refused)["content"],
        "hola\n-# `e n` is not a language code; set Target language in Translate's settings."
    );
}

#[test]
fn message_logger_never_takes_a_translation_for_an_edit() {
    let session = session();
    let mut original = message(SOMEONE, "Hallo");

    original["channel_id"] = json!("2");

    let mut logger = configured(MessageLogger::default(), json!({}));
    let mut plugin = configured(Translate::default(), json!({}));
    let mut arrival = Dispatch::new("MESSAGE_CREATE", None, original.clone());

    logger.on_dispatch(context(&session), &mut arrival);

    let translated = translate(&mut plugin, context(&session), &original, &german());
    let mut update = translated.redraws[0].clone();

    logger.on_dispatch(context(&session), &mut update);
    plugin.on_dispatch(context(&session), &mut update);

    assert_eq!(
        update.data["content"],
        "Hallo\n> Hello world. How are you?\n-# Translated from German"
    );
    assert!(logger.menu_commands(Snowflake(1)).is_empty());
}

#[test]
fn a_translation_stays_under_a_message_whose_earlier_versions_are_shown() {
    let session = session();
    let mut edited = message(SOMEONE, "Hallo Welt");

    edited["edited_timestamp"] = json!("2026-12-18T14:00:00.000000+00:00");

    let mut logger = configured(MessageLogger::default(), json!({}));
    let mut plugin = configured(Translate::default(), json!({}));
    let mut arrival = Dispatch::new("MESSAGE_CREATE", None, message(SOMEONE, "Hallo"));
    let mut edit = Dispatch::new("MESSAGE_UPDATE", None, edited.clone());

    logger.on_dispatch(context(&session), &mut arrival);
    logger.on_dispatch(context(&session), &mut edit);

    let translated = translate(&mut plugin, context(&session), &edited, &german());
    let mut update = translated.redraws[0].clone();

    logger.on_dispatch(context(&session), &mut update);

    let with_history = update.data["content"].as_str().unwrap().to_owned();

    plugin.on_dispatch(context(&session), &mut update);

    assert_ne!(with_history, "Hallo Welt");
    assert_eq!(
        update.data["content"],
        format!("{with_history}\n> Hello world. How are you?\n-# Translated from German")
    );
}

fn send(plugin: &mut Translate, content: &str) -> (RestRequest, RequestFlow) {
    let session = session();
    let mut send = request(
        Method::POST,
        "/api/v9/channels/1/messages",
        json!({ "content": content }),
    );

    let flow = plugin.on_request(context(&session), &mut send);

    (send, flow)
}

fn delivered(overrides: Value, content: &str, status: u16, answer: &Value) -> Value {
    let session = session();
    let mut plugin = configured(Translate::default(), overrides);

    let (mut send, flow) = send(&mut plugin, content);
    let RequestFlow::Fetch(mut fetches) = flow else {
        panic!("expected a translation request, got {flow:?}");
    };

    let flow = plugin.on_request_fetched(
        context(&session),
        &mut send,
        &[answered(fetches.remove(0), status, answer)],
    );

    assert_eq!(flow, RequestFlow::Forward);

    send.body.unwrap()["content"].clone()
}

#[test]
fn a_send_goes_out_translated_with_links_and_mentions_kept() {
    let settings = json!({ "auto_translate": true, "send_target_language": "de" });
    let german = json!([[["Hallo [[0]], schau [[1]]", "x", null]], null, "en"]);

    assert_eq!(
        delivered(
            settings,
            "Hello <@5>, look https://example.org/a",
            200,
            &german
        ),
        json!("Hallo <@5>, schau https://example.org/a")
    );
}

#[test]
fn the_original_goes_out_when_the_answer_is_no_use() {
    let settings = json!({ "auto_translate": true, "send_target_language": "de" });
    let german = json!([[["Hallo", "x", null]], null, "de"]);
    let lost = json!([[["Hallo dort", "x", null]], null, "en"]);

    assert_eq!(
        delivered(settings.clone(), "Hallo", 200, &german),
        json!("Hallo")
    );
    assert_eq!(
        delivered(settings.clone(), "Hello", 500, &json!({})),
        json!("Hello")
    );
    assert_eq!(
        delivered(settings, "Hello <@5>", 200, &lost),
        json!("Hello <@5>")
    );
}

#[test]
fn only_prose_sends_are_translated_and_within_four_seconds() {
    let mut on = configured(Translate::default(), json!({ "auto_translate": true }));
    let off = configured(Translate::default(), json!({}));
    let listing = head(Method::POST, "/api/v9/channels/1/messages");

    assert!(on.wants_request(&listing));
    assert!(!off.wants_request(&listing));

    for content in ["!play", "```rs\nlet x;\n```", "<@5> :)", ""] {
        assert_eq!(send(&mut on, content).1, RequestFlow::Forward, "{content}");
    }

    let RequestFlow::Fetch(fetches) = send(&mut on, "Bonjour").1 else {
        panic!("expected a translation request");
    };

    assert_eq!(fetches[0].timeout, Some(std::time::Duration::from_secs(4)));
}

#[test]
fn deepl_is_asked_with_the_key_at_the_host_the_key_names() {
    let settings = |key: &str| json!({ "service": "deepl", "deepl_key": key, "source_language": "de", "target_language": "en" });
    let asked = |key: &str| {
        let session = session();
        let mut plugin = configured(Translate::default(), settings(key));
        let original = message(SOMEONE, "Hallo");

        plugin
            .on_message_command(context(&session), &invocation(TRANSLATE, Some(&original)))
            .fetches
            .remove(0)
    };
    let free = asked("secret:fx");

    assert_eq!(
        free.target,
        FetchTarget::Web {
            url: "https://api-free.deepl.com/v2/translate".into()
        }
    );
    assert_eq!(
        free.headers,
        [(
            "authorization".to_owned(),
            "DeepL-Auth-Key secret:fx".to_owned()
        )]
    );
    assert_eq!(
        free.body,
        Some(json!({ "text": ["Hallo"], "target_lang": "EN-US", "source_lang": "DE" }))
    );
    assert_eq!(
        asked("secret").target,
        FetchTarget::Web {
            url: "https://api.deepl.com/v2/translate".into()
        }
    );
}

#[test]
fn deepl_answers_are_shown_and_a_missing_key_says_so() {
    let session = session();
    let mut keyed = configured(
        Translate::default(),
        json!({ "service": "deepl", "deepl_key": "k:fx" }),
    );
    let mut bare = configured(Translate::default(), json!({ "service": "deepl" }));
    let original = message(SOMEONE, "Hallo Welt");
    let answer =
        json!({ "translations": [{ "detected_source_language": "DE", "text": "Hello world" }] });

    let reply = translate(&mut keyed, context(&session), &original, &answer);
    let refused =
        bare.on_message_command(context(&session), &invocation(TRANSLATE, Some(&original)));

    assert_eq!(
        drawn(&mut keyed, context(&session), &reply)["content"],
        json!("Hallo Welt\n> Hello world\n-# Translated from German")
    );
    assert!(refused.fetches.is_empty());
    assert!(
        drawn(&mut bare, context(&session), &refused)["content"]
            .as_str()
            .unwrap()
            .contains("needs an API key")
    );
}
