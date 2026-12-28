use http::Method;
use serde_json::{Value, json};
use vibecord_plugin_api::{
    Fetch, FetchError, Fetched, HookContext, Plugin, PluginMeta, PluginSettings, RequestFlow,
    RequestHead, RestRequest, SettingSpec, Snowflake, SyntheticResponse,
};

use crate::routes;

const GREET_ROUTE: &[&str] = &["channels", "*", "greet"];
const STICKER_IDS: &str = "sticker_ids";
const AS_MESSAGE: &str = "message";
const SEND_TAG: &str = "greet-message";
const BAD_GATEWAY: u16 = 502;

static META: PluginMeta = PluginMeta {
    id: "greet-sticker-picker",
    name: "Greet Sticker Picker",
    description: "Waves at new members with a sticker of your choice instead of Discord's default one.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[],
    chat_commands: &[],
    settings: &[
        SettingSpec::text(
            "sticker_id",
            "The sticker's id (View Raw on a message with it shows its id); empty keeps Discord's choice.",
            "",
        ),
        SettingSpec::choice(
            "greet_mode",
            "How the sticker is sent.",
            "greet",
            &[
                ("greet", "As a greeting"),
                (AS_MESSAGE, "As a normal message"),
            ],
        ),
    ],
};

#[derive(Default)]
pub struct GreetStickerPicker {
    sticker: Option<Snowflake>,
    as_message: bool,
}

impl Plugin for GreetStickerPicker {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn configure(&mut self, settings: &PluginSettings) {
        self.sticker = settings.text("sticker_id").trim().parse().ok();
        self.as_message = settings.text("greet_mode") == AS_MESSAGE;
    }

    fn wants_request(&self, head: &RequestHead) -> bool {
        (self.sticker.is_some() || self.as_message) && head.matches(&Method::POST, GREET_ROUTE)
    }

    fn on_request(&mut self, _context: HookContext<'_>, request: &mut RestRequest) -> RequestFlow {
        let Some(body) = request.body.as_mut().and_then(Value::as_object_mut) else {
            return RequestFlow::Forward;
        };

        if !body.contains_key(STICKER_IDS) {
            return RequestFlow::Forward;
        }

        if let Some(sticker) = self.sticker {
            body.insert(STICKER_IDS.to_owned(), json!([sticker.json()]));
        }

        let Some(channel) = routes::channel_of(&request.head).filter(|_| self.as_message) else {
            return RequestFlow::Forward;
        };
        let mut message = body.clone();

        message.insert("content".to_owned(), json!(""));

        RequestFlow::Fetch(vec![
            Fetch::discord(Method::POST, format!("/channels/{channel}/messages"))
                .json(Value::Object(message))
                .tagged(SEND_TAG),
        ])
    }

    fn on_request_fetched(
        &mut self,
        _context: HookContext<'_>,
        _request: &mut RestRequest,
        fetched: &[Fetched],
    ) -> RequestFlow {
        match Fetched::tagged(fetched, SEND_TAG).map(|sent| &sent.result) {
            Some(Ok(response)) if response.is_success() => match response.json() {
                Some(message) => {
                    RequestFlow::Respond(SyntheticResponse::json(response.status, message))
                }

                None => RequestFlow::Respond(SyntheticResponse::no_content()),
            },

            Some(Err(FetchError::TimedOut { .. } | FetchError::Exchange { .. })) => {
                RequestFlow::Respond(SyntheticResponse::json(
                    BAD_GATEWAY,
                    json!({ "message": "vibecord could not tell whether the greeting was sent" }),
                ))
            }

            _ => RequestFlow::Forward,
        }
    }
}

#[cfg(test)]
mod tests {
    use vibecord_plugin_api::{FetchResponse, FetchTarget, Session};

    use super::*;
    use crate::testing::{configured, context, head, request};

    #[test]
    fn the_greeting_carries_the_chosen_sticker() {
        let mut plugin = configured(
            GreetStickerPicker::default(),
            json!({ "sticker_id": " 816087792291282944 " }),
        );
        let session = Session::default();
        let mut greet = request(
            Method::POST,
            "/api/v9/channels/5/greet",
            json!({ "sticker_ids": ["749054660769218631"], "message_reference": { "message_id": "9" } }),
        );

        assert!(plugin.wants_request(&greet.head));

        plugin.on_request(context(&session), &mut greet);

        assert_eq!(
            greet.body,
            Some(
                json!({ "sticker_ids": ["816087792291282944"], "message_reference": { "message_id": "9" } })
            )
        );
        assert!(
            !configured(GreetStickerPicker::default(), json!({}))
                .wants_request(&head(Method::POST, "/api/v9/channels/5/greet"))
        );
    }

    fn greet() -> RestRequest {
        request(
            Method::POST,
            "/api/v9/channels/5/greet",
            json!({ "sticker_ids": ["749054660769218631"], "message_reference": { "message_id": "9" } }),
        )
    }

    fn answered(fetch: &Fetch, result: Result<FetchResponse, FetchError>) -> Vec<Fetched> {
        vec![Fetched {
            fetch: fetch.clone(),
            result,
        }]
    }

    #[test]
    fn message_mode_posts_a_normal_message_and_answers_with_it() {
        let session = Session::default();
        let mut plugin = configured(
            GreetStickerPicker::default(),
            json!({ "greet_mode": "message" }),
        );
        let mut waved = greet();

        let RequestFlow::Fetch(fetches) = plugin.on_request(context(&session), &mut waved) else {
            panic!("expected a send");
        };

        assert_eq!(
            fetches[0].target,
            FetchTarget::Discord {
                route: "/channels/5/messages".into()
            }
        );
        assert_eq!(
            fetches[0].body,
            Some(
                json!({ "content": "", "sticker_ids": ["749054660769218631"], "message_reference": { "message_id": "9" } })
            )
        );

        let sent = answered(
            &fetches[0],
            Ok(FetchResponse {
                status: 200,
                content_type: None,
                body: br#"{"id":"11"}"#.to_vec(),
            }),
        );
        let refused = answered(
            &fetches[0],
            Ok(FetchResponse {
                status: 403,
                content_type: None,
                body: Vec::new(),
            }),
        );
        let lost = answered(
            &fetches[0],
            Err(FetchError::TimedOut {
                host: "discord.com".into(),
            }),
        );

        assert_eq!(
            plugin.on_request_fetched(context(&session), &mut waved, &sent),
            RequestFlow::Respond(SyntheticResponse::json(200, json!({ "id": "11" })))
        );
        assert_eq!(
            plugin.on_request_fetched(context(&session), &mut waved, &refused),
            RequestFlow::Forward
        );
        assert!(matches!(
            plugin.on_request_fetched(context(&session), &mut waved, &lost),
            RequestFlow::Respond(response) if response.status == BAD_GATEWAY
        ));
    }

    #[test]
    fn by_default_the_greeting_stays_a_greeting() {
        let session = Session::default();
        let mut plugin = configured(
            GreetStickerPicker::default(),
            json!({ "sticker_id": "816087792291282944" }),
        );

        assert_eq!(
            plugin.on_request(context(&session), &mut greet()),
            RequestFlow::Forward
        );
    }
}
