use http::Method;
use serde_json::Value;
use vibecord_plugin_api::{
    CommandReply, Fetch, Fetched, HookContext, Invocation, MessageCommand, MessageInvocation,
    Plugin, PluginMeta, PluginSettings, SettingKind, SettingSpec,
};

use crate::markdown;

const TRANSLATE: &str = "Translate";
const TARGET: &str = "target_language";
const SERVICE: &str = "service_url";
const DEFAULT_SERVICE: &str = "https://translate.googleapis.com/translate_a/single";
const TRANSLATION_TAG: &str = "translation";
const UNAVAILABLE: &str =
    "Discord no longer has this message (it was deleted, or fetching it failed).";

static META: PluginMeta = PluginMeta {
    id: "translate",
    name: "Translate",
    description: "Adds Translate to the Apps menu. The message text is sent to Google Translate (translate.googleapis.com) when you use it.",
    authors: &["vibecord"],
    enabled_by_default: false,
    settings: &[
        SettingSpec {
            key: TARGET,
            description: "Language code to translate into, such as en, de or pt-BR.",
            kind: SettingKind::Text { default: "en" },
        },
        SettingSpec {
            key: SERVICE,
            description: "The Google Translate endpoint the text is sent to.",
            kind: SettingKind::Text {
                default: DEFAULT_SERVICE,
            },
        },
    ],
    message_commands: &[MessageCommand {
        name: TRANSLATE,
        description: "Translates the message into your language.",
    }],
    chat_commands: &[],
};

pub struct Translate {
    target: String,
    service: String,
}

impl Default for Translate {
    fn default() -> Self {
        Self {
            target: "en".to_owned(),
            service: DEFAULT_SERVICE.to_owned(),
        }
    }
}

fn is_language_code(code: &str) -> bool {
    (2..=12).contains(&code.len())
        && code
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

fn percent_encode(text: &str) -> String {
    let mut encoded = String::with_capacity(text.len() * 3);

    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            encoded.push(char::from(byte));
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }

    encoded
}

fn request_url(service: &str, target: &str, text: &str) -> String {
    let separator = if service.contains('?') { '&' } else { '?' };

    format!(
        "{service}{separator}client=gtx&sl=auto&tl={}&dt=t&q={}",
        percent_encode(target),
        percent_encode(text)
    )
}

#[derive(Debug, PartialEq)]
struct Translation {
    text: String,
    source: Option<String>,
}

fn parse_translation(answer: &Value) -> Option<Translation> {
    let text: String = answer
        .get(0)?
        .as_array()?
        .iter()
        .filter_map(|segment| segment.get(0).and_then(Value::as_str))
        .collect();

    if text.is_empty() {
        return None;
    }

    Some(Translation {
        text,
        source: answer.get(2).and_then(Value::as_str).map(str::to_owned),
    })
}

impl Plugin for Translate {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn configure(&mut self, settings: &PluginSettings) {
        self.target = settings.text(TARGET).trim().to_owned();
        self.service = settings.text(SERVICE).trim().to_owned();
    }

    fn on_message_command(
        &mut self,
        _context: HookContext<'_>,
        invocation: &MessageInvocation<'_>,
    ) -> CommandReply {
        let Some(message) = invocation.message else {
            return CommandReply::text(UNAVAILABLE);
        };

        let content = message
            .get("content")
            .and_then(Value::as_str)
            .unwrap_or_default();

        if content.trim().is_empty() {
            return CommandReply::text("This message has no text to translate.");
        }

        if !is_language_code(&self.target) {
            return CommandReply::text(format!(
                "`{}` is not a language code; set `target_language` with `/vibecord`.",
                self.target
            ));
        }

        CommandReply::fetching(vec![
            Fetch::web(
                Method::GET,
                request_url(&self.service, &self.target, content),
            )
            .tagged(TRANSLATION_TAG),
        ])
    }

    fn on_fetched(
        &mut self,
        _context: HookContext<'_>,
        _invocation: Invocation<'_>,
        fetched: &[Fetched],
    ) -> CommandReply {
        let Some(result) = Fetched::tagged(fetched, TRANSLATION_TAG) else {
            return CommandReply::text("The translation was never requested.");
        };

        let response = match &result.result {
            Ok(response) if response.is_success() => response,
            Ok(response) => {
                return CommandReply::text(format!(
                    "Google Translate refused the request (HTTP {}).",
                    response.status
                ));
            }
            Err(error) => {
                return CommandReply::text(format!("Translating failed: {error}."));
            }
        };

        match response.json().as_ref().and_then(parse_translation) {
            Some(Translation { text, source }) => {
                let from = source.map_or_else(String::new, |source| format!(" from `{source}`"));

                CommandReply::text(format!(
                    "{text}\n{}",
                    markdown::subtext(&format!("Translated{from} by Google Translate"))
                ))
            }
            None => CommandReply::text("Google Translate answered with nothing to show."),
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use vibecord_plugin_api::{FetchError, FetchResponse, FetchTarget, Session, Snowflake};

    use super::*;
    use crate::testing::{configured, context};

    fn invocation(message: Option<&Value>) -> MessageInvocation<'_> {
        MessageInvocation {
            command: TRANSLATE,
            message_id: Snowflake(1),
            channel_id: Snowflake(2),
            guild_id: None,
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

    #[test]
    fn the_command_asks_the_service_for_the_target_language() {
        let session = Session::default();
        let message = json!({ "content": "¿Dónde está? a&b" });
        let mut plugin = configured(Translate::default(), json!({ "target_language": "de" }));

        let reply = plugin.on_message_command(context(&session), &invocation(Some(&message)));

        assert!(reply.content.is_empty());
        assert_eq!(
            reply.fetches[0].target,
            FetchTarget::Web {
                url: "https://translate.googleapis.com/translate_a/single?client=gtx&sl=auto&tl=de&dt=t&q=%C2%BFD%C3%B3nde%20est%C3%A1%3F%20a%26b".into()
            }
        );
    }

    #[test]
    fn the_answer_joins_the_segments_and_names_the_source() {
        let session = Session::default();
        let message = json!({ "content": "hola. adiós" });
        let mut plugin = configured(Translate::default(), json!({}));

        let fetch = plugin
            .on_message_command(context(&session), &invocation(Some(&message)))
            .fetches
            .remove(0);
        let body = json!([
            [["hello. ", "hola. ", null], ["goodbye", "adiós", null]],
            null,
            "es"
        ]);

        let reply = plugin.on_fetched(
            context(&session),
            Invocation::Message(invocation(Some(&message))),
            &[answered(fetch, 200, &body)],
        );

        assert_eq!(
            reply.content,
            "hello. goodbye\n-# Translated from `es` by Google Translate"
        );
    }

    #[test]
    fn failures_and_empty_messages_are_explained() {
        let session = Session::default();
        let mut plugin = configured(Translate::default(), json!({}));
        let mut bad_target = configured(Translate::default(), json!({ "target_language": "e n" }));
        let message = json!({ "content": "hola" });
        let fetch = Fetch::web(Method::GET, DEFAULT_SERVICE).tagged(TRANSLATION_TAG);

        let refused = plugin.on_fetched(
            context(&session),
            Invocation::Message(invocation(None)),
            &[answered(fetch.clone(), 429, &json!({}))],
        );
        let unreachable = plugin.on_fetched(
            context(&session),
            Invocation::Message(invocation(None)),
            &[Fetched {
                fetch,
                result: Err(FetchError::TimedOut {
                    host: "translate.googleapis.com".into(),
                }),
            }],
        );

        assert_eq!(
            refused.content,
            "Google Translate refused the request (HTTP 429)."
        );
        assert_eq!(
            unreachable.content,
            "Translating failed: translate.googleapis.com did not answer in time."
        );
        assert_eq!(
            plugin
                .on_message_command(context(&session), &invocation(None))
                .content,
            UNAVAILABLE
        );
        assert_eq!(
            plugin
                .on_message_command(
                    context(&session),
                    &invocation(Some(&json!({ "content": " " })))
                )
                .content,
            "This message has no text to translate."
        );
        assert!(
            bad_target
                .on_message_command(context(&session), &invocation(Some(&message)))
                .content
                .starts_with("`e n` is not a language code")
        );
    }
}
