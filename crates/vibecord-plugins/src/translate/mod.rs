mod languages;

use http::Method;
use serde_json::Value;
use vibecord_plugin_api::{
    CommandReply, Dispatch, DispatchFlow, Fetch, FetchResponse, Fetched, HookContext, Invocation,
    MessageCommand, MessageInvocation, Plugin, PluginMeta, PluginSettings, RequestHead,
    RestResponse, SettingSpec, Snowflake,
};

use crate::{bounded::Bounded, encoding::percent_encode, markdown, routes};

const TRANSLATE: &str = "Translate";
const HIDE: &str = "Hide Translation";
const TARGET: &str = "target_language";
const SERVICE: &str = "service_url";
const DEFAULT_SERVICE: &str = "https://translate.googleapis.com/translate_a/single";
const TRANSLATION_TAG: &str = "translation";
const FORM_TYPE: &str = "application/x-www-form-urlencoded";
const TOO_MANY_REQUESTS: u16 = 429;
const MAX_SHOWN: usize = 500;
const UNAVAILABLE: &str =
    "Discord no longer has this message (it was deleted, or fetching it failed).";

static META: PluginMeta = PluginMeta {
    id: "translate",
    name: "Translate",
    description: "Adds Translate to every message's menu: the translation shows right under the message until you choose Hide Translation or the message is edited. The message text is sent to Google Translate (translate.googleapis.com) when you use it.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    settings: &[
        SettingSpec::text(
            TARGET,
            "Language code to translate into, such as en, de or pt-BR.",
            "en",
        ),
        SettingSpec::text(
            SERVICE,
            "The Google Translate endpoint the text is sent to.",
            DEFAULT_SERVICE,
        ),
    ],
    message_commands: &[
        MessageCommand {
            name: TRANSLATE,
            description: "Shows the message's translation under it.",
            icon: None,
        },
        MessageCommand {
            name: HIDE,
            description: "Takes the translation away from under the message.",
            icon: None,
        },
    ],
    chat_commands: &[],
};

#[derive(Clone, Debug, PartialEq)]
struct Translation {
    text: String,
    source: Option<String>,
}

impl Translation {
    fn note(&self) -> String {
        match &self.source {
            Some(source) => format!("Translated from {}", languages::name(source)),
            None => "Translated".to_owned(),
        }
    }
}

struct Shown {
    original: String,
    translation: Translation,
}

impl Shown {
    fn render(&self) -> String {
        let quoted = self
            .translation
            .text
            .lines()
            .map(|line| format!("> {line}"))
            .collect::<Vec<_>>()
            .join("\n");

        format!(
            "{}\n{quoted}\n{}",
            self.original,
            markdown::subtext(&self.translation.note())
        )
    }
}

pub struct Translate {
    target: String,
    service: String,
    shown: Bounded<Snowflake, Shown>,
}

impl Default for Translate {
    fn default() -> Self {
        Self {
            target: "en".to_owned(),
            service: DEFAULT_SERVICE.to_owned(),
            shown: Bounded::new(MAX_SHOWN),
        }
    }
}

fn is_language_code(code: &str) -> bool {
    (2..=12).contains(&code.len())
        && code
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

fn request(service: &str, target: &str, text: &str) -> Fetch {
    let separator = if service.contains('?') { '&' } else { '?' };
    let url = format!(
        "{service}{separator}client=gtx&sl=auto&tl={}&dt=t",
        percent_encode(target)
    );
    let form = format!("q={}", percent_encode(text));

    Fetch::web(Method::POST, url)
        .bytes(FORM_TYPE, form.into_bytes())
        .tagged(TRANSLATION_TAG)
}

fn parse_translation(answer: &Value) -> Option<Translation> {
    let text: String = answer
        .get(0)?
        .as_array()?
        .iter()
        .filter_map(|segment| segment.get(0).and_then(Value::as_str))
        .collect();

    if text.trim().is_empty() {
        return None;
    }

    Some(Translation {
        text: text.trim_end().to_owned(),
        source: answer.get(2).and_then(Value::as_str).map(str::to_owned),
    })
}

fn content(message: &Value) -> &str {
    message
        .get("content")
        .and_then(Value::as_str)
        .unwrap_or_default()
}

fn located(message: &Value, invocation: &MessageInvocation<'_>) -> Value {
    let mut message = message.clone();

    message["channel_id"] = invocation.channel_id.json();

    if let Some(guild) = invocation.guild_id {
        message["guild_id"] = guild.json();
    }

    message
}

fn refusal(response: &FetchResponse) -> String {
    if response.status == TOO_MANY_REQUESTS {
        "Google Translate is turning requests from this machine away for now; try again in a few minutes.".to_owned()
    } else {
        format!(
            "Google Translate refused the request (HTTP {}).",
            response.status
        )
    }
}

impl Translate {
    fn show(&mut self, message: &mut Value) {
        let Some(id) = Snowflake::field(message, "id") else {
            return;
        };
        let Some(text) = message.get("content").and_then(Value::as_str) else {
            return;
        };

        match self.shown.get(&id) {
            Some(shown) if shown.original == text => {
                message["content"] = Value::String(shown.render());
            }

            Some(_) => self.shown.remove(&id),

            None => {}
        }
    }

    fn hide(&mut self, invocation: &MessageInvocation<'_>) -> CommandReply {
        self.shown.remove(&invocation.message_id);

        let Some(message) = invocation.message else {
            return CommandReply::text(UNAVAILABLE);
        };

        CommandReply::quiet().with_dispatch(Dispatch::new(
            "MESSAGE_UPDATE",
            None,
            located(message, invocation),
        ))
    }

    fn answer(
        &mut self,
        context: HookContext<'_>,
        invocation: &MessageInvocation<'_>,
        translation: Translation,
    ) -> CommandReply {
        let Some(message) = invocation.message else {
            return CommandReply::text(UNAVAILABLE);
        };

        let same_language = translation
            .source
            .as_deref()
            .is_some_and(|source| languages::base(source) == languages::base(&self.target));

        if same_language {
            return CommandReply::text(format!(
                "This message is already in {}.",
                languages::name(&self.target)
            ));
        }

        let own = context.session.user_id.is_some()
            && Snowflake::field(&message["author"], "id") == context.session.user_id;

        if own {
            return CommandReply::text(format!(
                "{}\n{}",
                translation.text,
                markdown::subtext(&translation.note())
            ));
        }

        let shown = Shown {
            original: content(message).to_owned(),
            translation,
        };
        let mut update = located(message, invocation);

        update["content"] = Value::String(shown.render());
        self.shown.insert(invocation.message_id, shown);

        CommandReply::quiet().with_dispatch(Dispatch::new("MESSAGE_UPDATE", None, update))
    }
}

impl Plugin for Translate {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn configure(&mut self, settings: &PluginSettings) {
        self.target = settings.text(TARGET).trim().to_owned();
        self.service = settings.address(SERVICE).to_owned();
    }

    fn menu_commands(&self, message: Snowflake) -> Vec<&'static str> {
        if self.shown.contains(&message) {
            vec![HIDE]
        } else {
            vec![TRANSLATE]
        }
    }

    fn wants_dispatch(&self, name: &str) -> bool {
        !self.shown.is_empty() && matches!(name, "MESSAGE_CREATE" | "MESSAGE_UPDATE")
    }

    fn on_dispatch(&mut self, _context: HookContext<'_>, event: &mut Dispatch) -> DispatchFlow {
        self.show(&mut event.data);

        DispatchFlow::Forward
    }

    fn wants_response(&self, head: &RequestHead) -> bool {
        !self.shown.is_empty() && routes::is_message_list(head)
    }

    fn on_response(
        &mut self,
        _context: HookContext<'_>,
        _head: &RequestHead,
        response: &mut RestResponse,
    ) {
        if let Some(Value::Array(page)) = response.body.as_mut() {
            for message in page {
                self.show(message);
            }
        }
    }

    fn on_message_command(
        &mut self,
        _context: HookContext<'_>,
        invocation: &MessageInvocation<'_>,
    ) -> CommandReply {
        if invocation.command == HIDE {
            return self.hide(invocation);
        }

        let Some(message) = invocation.message else {
            return CommandReply::text(UNAVAILABLE);
        };

        let text = content(message);

        if text.trim().is_empty() {
            return CommandReply::text("This message has no text to translate.");
        }

        if !is_language_code(&self.target) {
            return CommandReply::text(format!(
                "`{}` is not a language code; set **Target language** in Translate's settings.",
                self.target
            ));
        }

        CommandReply::fetching(vec![request(&self.service, &self.target, text)])
    }

    fn on_fetched(
        &mut self,
        context: HookContext<'_>,
        invocation: Invocation<'_>,
        fetched: &[Fetched],
    ) -> CommandReply {
        let Invocation::Message(invocation) = invocation else {
            return CommandReply::text("Translate only answers its message menu entries.");
        };
        let Some(result) = Fetched::tagged(fetched, TRANSLATION_TAG) else {
            return CommandReply::text("The translation was never requested.");
        };

        let response = match &result.result {
            Ok(response) if response.is_success() => response,
            Ok(response) => return CommandReply::text(refusal(response)),
            Err(error) => return CommandReply::text(format!("Translating failed: {error}.")),
        };

        match response.json().as_ref().and_then(parse_translation) {
            Some(translation) => self.answer(context, &invocation, translation),
            None => CommandReply::text("Google Translate answered with nothing to show."),
        }
    }
}

#[cfg(test)]
mod tests;
