use http::Method;
use serde_json::{Value, json};
use vibecord_plugin_api::{
    Dispatch, DispatchFlow, Fetch, FetchResponse, Fetched, HookContext, Plugin, PluginMeta,
    PluginSettings, PremiumType, RequestFlow, RequestHead, RestRequest, SettingSpec, Snowflake,
    SyntheticResponse,
};

use crate::{bounded::Bounded, routes, typed_send};

const PREFACE: &str = "preface";
const FORWARD_TAG: &str = "forward";
const SOURCE_TAG: &str = "source";
const PLAIN_TAG: &str = "plain";
const FORWARD_REFERENCE: u64 = 1;
const REMEMBERED: usize = 1000;
const UNAUTHORIZED: u16 = 401;
const TOO_MANY_REQUESTS: u16 = 429;
const SHORT_LIMIT: usize = 2000;
const LONG_LIMIT: usize = 4000;

static META: PluginMeta = PluginMeta {
    id: "better-forwards",
    name: "Better Forwards",
    description: "When a channel refuses a forwarded message, sends its text and file links there \
                  as an ordinary message instead.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[],
    chat_commands: &[],
    settings: &[SettingSpec::text(
        PREFACE,
        "A line written above the text, such as where it came from; leave empty for none.",
        "",
    )],
};

pub struct BetterForwards {
    preface: String,
    seen: Bounded<Snowflake, String>,
}

impl Default for BetterForwards {
    fn default() -> Self {
        Self {
            preface: String::new(),
            seen: Bounded::new(REMEMBERED),
        }
    }
}

struct Forwarded {
    source_channel: Snowflake,
    source_message: Snowflake,
}

fn forwarded(request: &RestRequest) -> Option<Forwarded> {
    let reference = request.body.as_ref()?.get("message_reference")?;

    if reference.get("type").and_then(Value::as_u64) != Some(FORWARD_REFERENCE) {
        return None;
    }

    Some(Forwarded {
        source_channel: Snowflake::field(reference, "channel_id")?,
        source_message: Snowflake::field(reference, "message_id")?,
    })
}

fn text_of(message: &Value) -> Option<String> {
    let message = message
        .pointer("/message_snapshots/0/message")
        .unwrap_or(message);
    let content = message.get("content").and_then(Value::as_str);
    let links = message
        .get("attachments")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|attachment| attachment.get("url").and_then(Value::as_str));

    let text = content
        .into_iter()
        .filter(|text| !text.is_empty())
        .chain(links)
        .collect::<Vec<_>>()
        .join("\n");

    (!text.is_empty()).then_some(text)
}

fn post(request: &RestRequest, body: Value, tag: &str) -> Option<Fetch> {
    let channel = routes::channel_of(&request.head)?;

    Some(
        Fetch::discord(Method::POST, format!("/channels/{channel}/messages"))
            .json(body)
            .tagged(tag),
    )
}

fn passed_back(response: &FetchResponse) -> RequestFlow {
    RequestFlow::Respond(SyntheticResponse::json(
        response.status,
        response.json().unwrap_or_else(|| json!({})),
    ))
}

impl BetterForwards {
    fn plain(&self, context: HookContext<'_>, request: &RestRequest, text: &str) -> Option<Fetch> {
        let limit = match context.session.premium {
            PremiumType::Nitro => LONG_LIMIT,
            _ => SHORT_LIMIT,
        };
        let content = if self.preface.is_empty() {
            text.to_owned()
        } else {
            format!("{}\n{text}", self.preface)
        };

        if content.chars().count() > limit {
            return None;
        }

        let mut body = json!({ "content": content, "allowed_mentions": { "parse": [] } });

        if let Some(nonce) = request.body.as_ref().and_then(|body| body.get("nonce")) {
            body["nonce"] = nonce.clone();
        }

        post(request, body, PLAIN_TAG)
    }

    fn refused(&self, context: HookContext<'_>, request: &RestRequest) -> RequestFlow {
        let Some(forward) = forwarded(request) else {
            return RequestFlow::Forward;
        };

        match self.seen.get(&forward.source_message) {
            Some(text) => self
                .plain(context, request, text)
                .map_or(RequestFlow::Forward, |fetch| {
                    RequestFlow::Fetch(vec![fetch])
                }),
            None => RequestFlow::Fetch(vec![
                Fetch::discord(
                    Method::GET,
                    format!(
                        "/channels/{}/messages?around={}&limit=1",
                        forward.source_channel, forward.source_message
                    ),
                )
                .tagged(SOURCE_TAG),
            ]),
        }
    }

    fn plain_from_page(
        &self,
        context: HookContext<'_>,
        request: &RestRequest,
        page: &Value,
    ) -> Option<Fetch> {
        let wanted = forwarded(request)?.source_message;
        let message = page
            .as_array()?
            .iter()
            .find(|message| Snowflake::field(message, "id") == Some(wanted))?;

        self.plain(context, request, &text_of(message)?)
    }
}

impl Plugin for BetterForwards {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn configure(&mut self, settings: &PluginSettings) {
        self.preface = settings.text(PREFACE).trim().to_owned();
    }

    fn wants_dispatch(&self, name: &str) -> bool {
        matches!(name, "MESSAGE_CREATE" | "MESSAGE_UPDATE")
    }

    fn on_dispatch(&mut self, _context: HookContext<'_>, event: &mut Dispatch) -> DispatchFlow {
        if event.data.get("content").is_some()
            && let Some(id) = Snowflake::field(&event.data, "id")
        {
            match text_of(&event.data) {
                Some(text) => self.seen.insert(id, text),
                None => self.seen.remove(&id),
            }
        }

        DispatchFlow::Forward
    }

    fn wants_request(&self, head: &RequestHead) -> bool {
        routes::is_message_send(head)
    }

    fn on_request(&mut self, _context: HookContext<'_>, request: &mut RestRequest) -> RequestFlow {
        if forwarded(request).is_none() {
            return RequestFlow::Forward;
        }

        request
            .body
            .clone()
            .and_then(|body| post(request, body, FORWARD_TAG))
            .map_or(RequestFlow::Forward, |fetch| {
                RequestFlow::Fetch(vec![fetch])
            })
    }

    fn on_request_fetched(
        &mut self,
        context: HookContext<'_>,
        request: &mut RestRequest,
        fetched: &[Fetched],
    ) -> RequestFlow {
        if let Some(sent) = Fetched::tagged(fetched, FORWARD_TAG) {
            return match sent.response() {
                Some(response)
                    if (400..500).contains(&response.status)
                        && response.status != UNAUTHORIZED
                        && response.status != TOO_MANY_REQUESTS =>
                {
                    self.refused(context, request)
                }

                Some(response) => passed_back(response),
                None => typed_send::unsure_whether_sent(sent).unwrap_or(RequestFlow::Forward),
            };
        }

        if let Some(source) = Fetched::tagged(fetched, SOURCE_TAG) {
            return source
                .success_json()
                .and_then(|page| self.plain_from_page(context, request, &page))
                .map_or(RequestFlow::Forward, |fetch| {
                    RequestFlow::Fetch(vec![fetch])
                });
        }

        let Some(plain) = Fetched::tagged(fetched, PLAIN_TAG) else {
            return RequestFlow::Forward;
        };

        plain
            .response()
            .map(passed_back)
            .or_else(|| typed_send::unsure_whether_sent(plain))
            .unwrap_or(RequestFlow::Forward)
    }
}

#[cfg(test)]
mod tests {
    use vibecord_plugin_api::{FetchError, FetchTarget, Session};

    use super::*;
    use crate::testing::{configured, context, request};

    fn forward() -> RestRequest {
        request(
            Method::POST,
            "/api/v9/channels/5/messages",
            json!({ "content": "", "nonce": "n", "message_reference": {
                "type": 1, "channel_id": "6", "message_id": "9",
            } }),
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

    fn step(plugin: &mut BetterForwards, fetch: Fetch, status: u16, body: Value) -> RequestFlow {
        let session = Session::default();

        plugin.on_request_fetched(
            context(&session),
            &mut forward(),
            &answered(fetch, status, body),
        )
    }

    fn first(plugin: &mut BetterForwards) -> Fetch {
        let session = Session::default();

        fetch_of(plugin.on_request(context(&session), &mut forward()))
    }

    #[test]
    fn a_forward_without_an_answer_is_not_sent_twice() {
        let session = Session::default();
        let mut plugin = configured(BetterForwards::default(), json!({}));

        let unanswered = vec![Fetched {
            fetch: first(&mut plugin),
            result: Err(FetchError::TimedOut {
                host: "discord.com".into(),
            }),
        }];
        let flow = plugin.on_request_fetched(context(&session), &mut forward(), &unanswered);

        assert!(matches!(flow, RequestFlow::Respond(answer) if answer.status == 502));
    }

    #[test]
    fn a_refused_forward_becomes_a_plain_message() {
        let mut plugin = configured(
            BetterForwards::default(),
            json!({ "preface": "Forwarded:" }),
        );
        let original = json!({
            "id": "9",
            "content": "news",
            "attachments": [{ "url": "https://cdn.example/a.png" }],
        });

        let attempt = first(&mut plugin);

        assert_eq!(attempt.body, forward().body);

        let source = fetch_of(step(&mut plugin, attempt, 403, json!({})));

        assert_eq!(
            source.target,
            FetchTarget::Discord {
                route: "/channels/6/messages?around=9&limit=1".into()
            }
        );

        let plain = fetch_of(step(&mut plugin, source, 200, json!([original])));

        assert_eq!(
            plain.body,
            Some(json!({
                "content": "Forwarded:\nnews\nhttps://cdn.example/a.png",
                "allowed_mentions": { "parse": [] },
                "nonce": "n",
            }))
        );
        assert_eq!(
            step(&mut plugin, plain, 200, json!({ "id": "1" })),
            RequestFlow::Respond(SyntheticResponse::json(200, json!({ "id": "1" })))
        );
    }

    #[test]
    fn a_remembered_message_needs_no_fetch_and_a_forwarded_one_gives_its_snapshot() {
        let session = Session::default();
        let mut plugin = BetterForwards::default();

        plugin.on_dispatch(
            context(&session),
            &mut Dispatch::new(
                "MESSAGE_CREATE",
                None,
                json!({ "id": "9", "content": "", "message_snapshots": [{ "message": { "content": "inner" } }] }),
            ),
        );

        let attempt = first(&mut plugin);
        let plain = fetch_of(step(&mut plugin, attempt, 400, json!({})));

        assert_eq!(plain.body.unwrap()["content"], json!("inner"));
    }

    #[test]
    fn other_answers_are_passed_back_and_other_sends_left_alone() {
        let session = Session::default();
        let mut plugin = BetterForwards::default();
        let mut reply = request(
            Method::POST,
            "/api/v9/channels/5/messages",
            json!({ "content": "x", "message_reference": { "message_id": "9" } }),
        );

        assert_eq!(
            plugin.on_request(context(&session), &mut reply),
            RequestFlow::Forward
        );

        for status in [200, 429, 503] {
            let attempt = first(&mut plugin);

            assert_eq!(
                step(&mut plugin, attempt, status, json!({ "s": status })),
                RequestFlow::Respond(SyntheticResponse::json(status, json!({ "s": status })))
            );
        }

        let attempt = first(&mut plugin);
        let source = fetch_of(step(&mut plugin, attempt, 403, json!({})));

        assert_eq!(
            step(
                &mut plugin,
                source,
                200,
                json!([{ "id": "8", "content": "other" }])
            ),
            RequestFlow::Forward
        );
    }
}
