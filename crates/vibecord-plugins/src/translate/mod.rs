mod languages;

use http::Method;
use serde_json::{Value, json};
use vibecord_plugin_api::{
    CommandReply, Dispatch, DispatchFlow, Fetch, FetchResponse, Fetched, HookContext, Invocation,
    MenuIcon, MessageCommand, MessageInvocation, Plugin, PluginMeta, PluginSettings, RequestHead,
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
const SUPPRESS_EMBEDS: u64 = 1 << 2;
const TRANSLATING: &str = "Translating…";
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
            icon: Some(MenuIcon::Translate),
        },
        MessageCommand {
            name: HIDE,
            description: "Takes the translation away from under the message.",
            icon: Some(MenuIcon::Hide),
        },
    ],
    chat_commands: &[],
};

#[derive(Clone, Debug, PartialEq)]
struct Translation {
    text: String,
    source: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
enum Note {
    Translated(Translation),
    Remark(String),
}

impl Note {
    fn translation(&self) -> Option<&str> {
        match self {
            Self::Translated(translation) => Some(&translation.text),
            Self::Remark(_) => None,
        }
    }

    fn caption(&self) -> String {
        match self {
            Self::Translated(Translation {
                source: Some(source),
                ..
            }) => format!("Translated from {}", languages::name(source)),
            Self::Translated(_) => "Translated".to_owned(),
            Self::Remark(remark) => remark.clone(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Place {
    Content,
    Embed,
}

struct Shown {
    original: String,
    edited_at: Option<String>,
    note: Note,
    place: Place,
}

impl Shown {
    fn is_of(&self, message: &Value) -> bool {
        self.edited_at.as_deref() == edited_at(message) || self.original == content(message)
    }

    fn draw_on(&self, message: &mut Value) {
        match self.place {
            Place::Content => {
                message["content"] = Value::String(self.under(content(message)));
            }

            Place::Embed => self.embed_in(message),
        }
    }

    fn under(&self, original: &str) -> String {
        let original = Some(original.to_owned()).filter(|text| !text.is_empty());
        let quoted = self.note.translation().map(|text| {
            text.lines()
                .map(|line| format!("> {line}"))
                .collect::<Vec<_>>()
                .join("\n")
        });
        let caption = markdown::subtext(&self.note.caption());

        [original, quoted, Some(caption)]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn embed(&self) -> Value {
        let caption = self.note.caption();

        match self.note.translation() {
            Some(text) => json!({
                "type": "rich",
                "description": text,
                "footer": { "text": caption },
            }),
            None => json!({ "type": "rich", "description": markdown::subtext(&caption) }),
        }
    }

    fn embed_in(&self, message: &mut Value) {
        let embed = self.embed();

        match message.get_mut("embeds").and_then(Value::as_array_mut) {
            Some(embeds) if embeds.contains(&embed) => {}
            Some(embeds) => embeds.push(embed),
            None => message["embeds"] = json!([embed]),
        }

        if let Some(flags) = message.get("flags").and_then(Value::as_u64) {
            message["flags"] = json!(flags & !SUPPRESS_EMBEDS);
        }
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

fn edited_at(message: &Value) -> Option<&str> {
    message.get("edited_timestamp").and_then(Value::as_str)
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

        if message.get("content").is_none() {
            return;
        }

        match self.shown.get(&id) {
            Some(shown) if shown.is_of(message) => {
                shown.draw_on(message);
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

        CommandReply::quiet().redrawing(located(message, invocation))
    }

    fn place(context: HookContext<'_>, message: &Value) -> Place {
        let own = context.session.user_id.is_some()
            && Snowflake::field(&message["author"], "id") == context.session.user_id;

        if own { Place::Embed } else { Place::Content }
    }

    fn annotate(
        &mut self,
        context: HookContext<'_>,
        invocation: &MessageInvocation<'_>,
        message: &Value,
        note: Note,
    ) {
        let shown = Shown {
            original: content(message).to_owned(),
            edited_at: edited_at(message).map(str::to_owned),
            note,
            place: Self::place(context, message),
        };

        self.shown.insert(invocation.message_id, shown);
    }

    fn note_for(&self, translation: Translation) -> Note {
        let same_language = translation
            .source
            .as_deref()
            .is_some_and(|source| languages::base(source) == languages::base(&self.target));

        if same_language {
            Note::Remark(format!("Already in {}", languages::name(&self.target)))
        } else {
            Note::Translated(translation)
        }
    }

    fn outcome(&self, fetched: &[Fetched]) -> Note {
        let remark = |text: &str| Note::Remark(text.to_owned());

        let Some(result) = Fetched::tagged(fetched, TRANSLATION_TAG) else {
            return remark("The translation was never requested.");
        };

        let response = match &result.result {
            Ok(response) if response.is_success() => response,
            Ok(response) => return Note::Remark(refusal(response)),
            Err(error) => return Note::Remark(format!("Translating failed: {error}.")),
        };

        match response.json().as_ref().and_then(parse_translation) {
            Some(translation) => self.note_for(translation),
            None => remark("Google Translate answered with nothing to show."),
        }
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
        match self.shown.get(&message).map(|shown| &shown.note) {
            Some(Note::Translated(_)) => vec![HIDE],
            Some(Note::Remark(_)) => vec![TRANSLATE, HIDE],
            None => vec![TRANSLATE],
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
        context: HookContext<'_>,
        invocation: &MessageInvocation<'_>,
    ) -> CommandReply {
        if invocation.command == HIDE {
            return self.hide(invocation);
        }

        let Some(message) = invocation.message else {
            return CommandReply::text(UNAVAILABLE);
        };

        let text = content(message);

        let remark = if text.trim().is_empty() {
            Some("This message has no text to translate.".to_owned())
        } else if !is_language_code(&self.target) {
            Some(format!(
                "`{}` is not a language code; set Target language in Translate's settings.",
                self.target
            ))
        } else {
            None
        };

        if let Some(remark) = remark {
            self.annotate(context, invocation, message, Note::Remark(remark));

            return CommandReply::quiet().redrawing(located(message, invocation));
        }

        let fetch = request(&self.service, &self.target, text);

        self.annotate(
            context,
            invocation,
            message,
            Note::Remark(TRANSLATING.to_owned()),
        );

        CommandReply::fetching_quietly(vec![fetch]).redrawing(located(message, invocation))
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
        let Some(message) = invocation.message else {
            return CommandReply::text(UNAVAILABLE);
        };

        let hidden_or_edited = self
            .shown
            .get(&invocation.message_id)
            .is_none_or(|shown| !shown.is_of(message));

        if hidden_or_edited {
            return CommandReply::quiet();
        }

        let note = self.outcome(fetched);

        self.annotate(context, &invocation, message, note);

        CommandReply::quiet().redrawing(located(message, &invocation))
    }
}

#[cfg(test)]
mod tests;
