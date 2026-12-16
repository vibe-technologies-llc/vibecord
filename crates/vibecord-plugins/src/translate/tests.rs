use http::Method;
use serde_json::{Value, json};
use vibecord_plugin_api::{
    CommandReply, FetchError, FetchResponse, FetchTarget, HookContext, Invocation,
    MessageInvocation, Plugin, RawBody, RestResponse, Session, Snowflake,
};

use super::*;
use crate::testing::{configured, context, head};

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

    assert!(reply.content.is_empty());
    assert_eq!(reply.dispatches[0].name, "MESSAGE_UPDATE");
    assert_eq!(
        reply.dispatches[0].data["content"],
        "Hallo Welt. Wie geht's?\n> Hello world. How are you?\n-# Translated from German"
    );
    assert_eq!(reply.dispatches[0].data["channel_id"], "2");
    assert_eq!(reply.dispatches[0].data["guild_id"], "3");
    assert_eq!(plugin.menu_commands(Snowflake(1)), [HIDE]);

    let mut later = Dispatch::new("MESSAGE_UPDATE", None, original.clone());

    plugin.on_dispatch(context(&session), &mut later);

    assert_eq!(later.data["content"], reply.dispatches[0].data["content"]);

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
        hidden.dispatches[0].data["content"],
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

    let mut edit = Dispatch::new("MESSAGE_UPDATE", None, message(SOMEONE, "Tschüss"));

    plugin.on_dispatch(context(&session), &mut edit);

    assert_eq!(edit.data["content"], "Tschüss");
    assert_eq!(plugin.menu_commands(Snowflake(1)), [TRANSLATE]);
}

#[test]
fn own_messages_and_messages_already_in_the_language_are_answered_apart() {
    let session = session();
    let mut plugin = configured(Translate::default(), json!({}));

    let own = translate(
        &mut plugin,
        context(&session),
        &message(ME, "Hallo Welt"),
        &german(),
    );
    let english = translate(
        &mut plugin,
        context(&session),
        &message(SOMEONE, "hello"),
        &json!([[["hello", "hello", null]], null, "en"]),
    );

    assert_eq!(
        own.content,
        "Hello world. How are you?\n-# Translated from German"
    );
    assert!(own.dispatches.is_empty());
    assert_eq!(english.content, "This message is already in English.");
    assert!(english.dispatches.is_empty());
    assert_eq!(plugin.menu_commands(Snowflake(1)), [TRANSLATE]);
}

#[test]
fn failures_and_empty_messages_are_explained() {
    let session = session();
    let mut plugin = configured(Translate::default(), json!({}));
    let mut bad_target = configured(Translate::default(), json!({ "target_language": "e n" }));
    let original = message(SOMEONE, "hola");
    let fetch = request(DEFAULT_SERVICE, "en", "hola");
    let at = Invocation::Message(invocation(TRANSLATE, Some(&original)));

    let limited = plugin.on_fetched(
        context(&session),
        at,
        &[answered(fetch.clone(), 429, &json!({}))],
    );
    let refused = plugin.on_fetched(
        context(&session),
        at,
        &[answered(fetch.clone(), 400, &json!({}))],
    );
    let unreachable = plugin.on_fetched(
        context(&session),
        at,
        &[Fetched {
            fetch,
            result: Err(FetchError::TimedOut {
                host: "translate.googleapis.com".into(),
            }),
        }],
    );

    assert!(
        limited
            .content
            .starts_with("Google Translate is turning requests")
    );
    assert_eq!(
        refused.content,
        "Google Translate refused the request (HTTP 400)."
    );
    assert_eq!(
        unreachable.content,
        "Translating failed: translate.googleapis.com did not answer in time."
    );
    assert_eq!(
        plugin
            .on_message_command(context(&session), &invocation(TRANSLATE, None))
            .content,
        UNAVAILABLE
    );
    assert_eq!(
        plugin
            .on_message_command(
                context(&session),
                &invocation(TRANSLATE, Some(&message(SOMEONE, " ")))
            )
            .content,
        "This message has no text to translate."
    );
    assert!(
        bad_target
            .on_message_command(context(&session), &invocation(TRANSLATE, Some(&original)))
            .content
            .starts_with("`e n` is not a language code")
    );
}
