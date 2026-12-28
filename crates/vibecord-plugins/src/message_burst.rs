use http::Method;
use serde_json::{Value, json};
use vibecord_plugin_api::{
    Dispatch, DispatchFlow, Fetch, Fetched, HookContext, Plugin, PluginMeta, PluginSettings,
    RequestFlow, RequestHead, RestRequest, SettingSpec, Snowflake, SyntheticResponse, Timestamp,
};

use crate::{bounded::Bounded, routes, typed_send};

const SECONDS: &str = "seconds";
const LATEST_TAG: &str = "latest";
const APPEND_TAG: &str = "append";
const DEFAULT_MESSAGE: u64 = 0;
const MAX_CHANNELS: usize = 500;
const MESSAGE_LIMIT: usize = 2000;
const CARRIED: &[&str] = &["attachments", "sticker_items", "components", "poll"];
const PINGS: &[&str] = &["<@", "@everyone", "@here"];

static META: PluginMeta = PluginMeta {
    id: "message-burst",
    name: "Message Burst",
    description: "A message sent a few seconds after your last one, with nothing in between, is \
                  added to that message as a new line. Messages that mention anyone are sent \
                  on their own, since an edit pings nobody.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[],
    chat_commands: &[],
    settings: &[SettingSpec::integer(
        SECONDS,
        "How soon after your last message the next one joins it.",
        5,
        1,
        60,
    )],
};

#[derive(Clone, Copy)]
struct Last {
    id: Snowflake,
    at: Timestamp,
}

pub struct MessageBurst {
    window_millis: i64,
    last: Bounded<Snowflake, Last>,
}

impl Default for MessageBurst {
    fn default() -> Self {
        Self {
            window_millis: 5000,
            last: Bounded::new(MAX_CHANNELS),
        }
    }
}

fn is_plain(context: HookContext<'_>, message: &Value) -> bool {
    let own = message
        .get("author")
        .and_then(|author| Snowflake::field(author, "id"))
        .is_some_and(|author| context.session.is_self(author));
    let default_kind = message
        .get("type")
        .and_then(Value::as_u64)
        .is_none_or(|kind| kind == DEFAULT_MESSAGE);
    let carries = CARRIED.iter().any(|key| {
        message.get(key).is_some_and(|value| {
            !value.is_null() && value.as_array().is_none_or(|items| !items.is_empty())
        })
    });

    own && default_kind && !carries && !typed_send::is_ephemeral(message)
}

fn appendable(request: &RestRequest) -> Option<&str> {
    let body = request.body.as_ref()?;
    let replies = body
        .get("message_reference")
        .is_some_and(|value| !value.is_null());
    let flagged = body
        .get("flags")
        .and_then(Value::as_u64)
        .is_some_and(|flags| flags != 0);
    let spoken = body.get("tts").and_then(Value::as_bool) == Some(true);
    let content = typed_send::text_only(request)?;

    let plain = !replies
        && !flagged
        && !spoken
        && !content.trim().is_empty()
        && !PINGS.iter().any(|ping| content.contains(ping));

    plain.then_some(content)
}

impl MessageBurst {
    fn append_to(
        &self,
        context: HookContext<'_>,
        request: &RestRequest,
        latest: &Value,
    ) -> Option<Fetch> {
        let channel = routes::channel_of(&request.head)?;
        let last = self.last.get(&channel)?;
        let message = latest.as_array()?.first()?;

        if Snowflake::field(message, "id") != Some(last.id) || !is_plain(context, message) {
            return None;
        }

        let before = message
            .get("content")
            .and_then(Value::as_str)
            .filter(|content| !content.is_empty())?;
        let joined = format!("{before}\n{}", appendable(request)?);

        if joined.chars().count() > MESSAGE_LIMIT {
            return None;
        }

        Some(
            Fetch::discord(
                Method::PATCH,
                format!("/channels/{channel}/messages/{}", last.id),
            )
            .json(json!({ "content": joined }))
            .tagged(APPEND_TAG),
        )
    }

    fn remember_edit(&mut self, context: HookContext<'_>, request: &RestRequest, edited: &Value) {
        if let Some(channel) = routes::channel_of(&request.head)
            && let Some(id) = Snowflake::field(edited, "id")
        {
            self.last.insert(
                channel,
                Last {
                    id,
                    at: context.now,
                },
            );
        }
    }
}

impl Plugin for MessageBurst {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn configure(&mut self, settings: &PluginSettings) {
        self.window_millis = settings.integer(SECONDS) * 1000;
    }

    fn wants_dispatch(&self, name: &str) -> bool {
        matches!(
            name,
            "READY" | "MESSAGE_CREATE" | "MESSAGE_DELETE" | "MESSAGE_DELETE_BULK"
        )
    }

    fn on_dispatch(&mut self, context: HookContext<'_>, event: &mut Dispatch) -> DispatchFlow {
        let data = &event.data;

        if event.is("READY") {
            self.last.clear();

            return DispatchFlow::Forward;
        }

        let Some(channel) = Snowflake::field(data, "channel_id") else {
            return DispatchFlow::Forward;
        };

        match event.name.as_str() {
            "MESSAGE_CREATE" => match Snowflake::field(data, "id") {
                Some(id) if is_plain(context, data) => self.last.insert(
                    channel,
                    Last {
                        id,
                        at: context.now,
                    },
                ),

                _ if typed_send::is_ephemeral(data) => {}
                _ => self.last.remove(&channel),
            },

            _ => {
                let held = self.last.get(&channel).map(|last| last.id);
                let gone = Snowflake::field(data, "id") == held
                    || data
                        .get("ids")
                        .and_then(Value::as_array)
                        .into_iter()
                        .flatten()
                        .any(|id| Snowflake::from_json(id) == held);

                if held.is_some() && gone {
                    self.last.remove(&channel);
                }
            }
        }

        DispatchFlow::Forward
    }

    fn wants_request(&self, head: &RequestHead) -> bool {
        !self.last.is_empty() && routes::is_message_send(head)
    }

    fn on_request(&mut self, context: HookContext<'_>, request: &mut RestRequest) -> RequestFlow {
        let Some(channel) = routes::channel_of(&request.head) else {
            return RequestFlow::Forward;
        };
        let recent = self
            .last
            .get(&channel)
            .is_some_and(|last| context.now.unix_millis - last.at.unix_millis < self.window_millis);

        if !recent || appendable(request).is_none() {
            return RequestFlow::Forward;
        }

        RequestFlow::Fetch(vec![
            Fetch::discord(Method::GET, format!("/channels/{channel}/messages?limit=1"))
                .tagged(LATEST_TAG),
        ])
    }

    fn on_request_fetched(
        &mut self,
        context: HookContext<'_>,
        request: &mut RestRequest,
        fetched: &[Fetched],
    ) -> RequestFlow {
        if let Some(latest) = Fetched::tagged(fetched, LATEST_TAG).and_then(Fetched::success_json) {
            return match self.append_to(context, request, &latest) {
                Some(append) => RequestFlow::Fetch(vec![append]),
                None => RequestFlow::Forward,
            };
        }

        let Some(append) = Fetched::tagged(fetched, APPEND_TAG) else {
            return RequestFlow::Forward;
        };
        let Some(mut edited) = append.success_json() else {
            return typed_send::unsure_whether_sent(append).unwrap_or(RequestFlow::Forward);
        };

        self.remember_edit(context, request, &edited);

        if let Some(nonce) = request.body.as_ref().and_then(|body| body.get("nonce"))
            && let Some(object) = edited.as_object_mut()
        {
            object.insert("nonce".to_owned(), nonce.clone());
        }

        RequestFlow::Respond(SyntheticResponse::json(200, edited))
    }
}

#[cfg(test)]
mod tests {
    use vibecord_plugin_api::{FetchResponse, FetchTarget, Session};

    use super::*;
    use crate::testing::{NOW, configured, request};

    fn session() -> Session {
        Session {
            user_id: Some(Snowflake(1)),
            ..Session::default()
        }
    }

    fn at(session: &Session, seconds: i64) -> HookContext<'_> {
        HookContext {
            session,
            now: Timestamp::from_unix_millis(NOW.unix_millis + seconds * 1000),
        }
    }

    fn message(id: &str, author: &str, content: &str) -> Value {
        json!({ "id": id, "channel_id": "5", "author": { "id": author }, "content": content, "type": 0, "attachments": [] })
    }

    fn created(plugin: &mut MessageBurst, message: Value) {
        let session = session();

        plugin.on_dispatch(
            at(&session, 0),
            &mut Dispatch::new("MESSAGE_CREATE", None, message),
        );
    }

    fn send(content: &str) -> RestRequest {
        request(
            Method::POST,
            "/api/v9/channels/5/messages",
            json!({ "content": content, "nonce": "n1" }),
        )
    }

    fn answered(fetch: Fetch, status: u16, body: Value) -> Vec<Fetched> {
        vec![Fetched {
            fetch,
            result: Ok(FetchResponse {
                status,
                content_type: None,
                body: body.to_string().into_bytes(),
            }),
        }]
    }

    fn fetch_of(flow: RequestFlow) -> Fetch {
        match flow {
            RequestFlow::Fetch(mut fetches) => fetches.remove(0),
            other => panic!("expected a fetch, got {other:?}"),
        }
    }

    #[test]
    fn a_quick_second_message_is_appended_and_answered_with_the_edit() {
        let session = session();
        let mut plugin = MessageBurst::default();
        let mut second = send("two");

        created(&mut plugin, message("10", "1", "one"));

        let latest = fetch_of(plugin.on_request(at(&session, 2), &mut second));
        let patch = fetch_of(plugin.on_request_fetched(
            at(&session, 2),
            &mut second,
            &answered(latest, 200, json!([message("10", "1", "one")])),
        ));

        assert_eq!(patch.method, Method::PATCH);
        assert_eq!(
            patch.target,
            FetchTarget::Discord {
                route: "/channels/5/messages/10".into()
            }
        );
        assert_eq!(patch.body, Some(json!({ "content": "one\ntwo" })));

        let flow = plugin.on_request_fetched(
            at(&session, 2),
            &mut second,
            &answered(patch.clone(), 200, message("10", "1", "one\ntwo")),
        );
        let mut expected = message("10", "1", "one\ntwo");

        expected["nonce"] = json!("n1");

        assert_eq!(
            flow,
            RequestFlow::Respond(SyntheticResponse::json(200, expected))
        );
        assert_eq!(
            plugin.on_request_fetched(
                at(&session, 2),
                &mut second,
                &answered(patch, 403, json!({}))
            ),
            RequestFlow::Forward
        );
    }

    #[test]
    fn late_answered_or_dressed_messages_are_sent_as_typed() {
        let session = session();
        let mut plugin = configured(MessageBurst::default(), json!({ "seconds": 3 }));

        created(&mut plugin, message("10", "1", "one"));

        for mut other in [
            send("hi <@2>"),
            send("@here"),
            send("  "),
            request(
                Method::POST,
                "/api/v9/channels/5/messages",
                json!({ "content": "x", "message_reference": { "message_id": "1" } }),
            ),
            request(
                Method::POST,
                "/api/v9/channels/5/messages",
                json!({ "content": "x", "flags": 4096 }),
            ),
        ] {
            assert_eq!(
                plugin.on_request(at(&session, 1), &mut other),
                RequestFlow::Forward
            );
        }

        assert_eq!(
            plugin.on_request(at(&session, 3), &mut send("late")),
            RequestFlow::Forward
        );

        created(&mut plugin, message("11", "2", "theirs"));

        assert_eq!(
            plugin.on_request(at(&session, 1), &mut send("two")),
            RequestFlow::Forward
        );
    }

    #[test]
    fn what_discord_says_is_last_decides() {
        let session = session();
        let mut plugin = MessageBurst::default();
        let mut long = send(&"x".repeat(1997));

        created(&mut plugin, message("10", "1", "one"));

        for latest in [
            json!([message("11", "2", "theirs")]),
            json!([message("10", "1", "one")]),
            json!({}),
        ] {
            let fetch = fetch_of(plugin.on_request(at(&session, 1), &mut long));

            assert_eq!(
                plugin.on_request_fetched(
                    at(&session, 1),
                    &mut long,
                    &answered(fetch, 200, latest)
                ),
                RequestFlow::Forward
            );
        }
    }
}
