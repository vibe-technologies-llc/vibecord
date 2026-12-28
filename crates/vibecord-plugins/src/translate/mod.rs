pub(crate) mod languages;
mod outgoing;
pub(crate) mod service;

use serde_json::{Value, json};
use vibecord_plugin_api::{
    CommandReply, Condition, Dispatch, DispatchFlow, Fetched, HookContext, Invocation, MenuIcon,
    MessageCommand, MessageInvocation, Plugin, PluginMeta, PluginSettings, RequestFlow,
    RequestHead, RestRequest, RestResponse, SettingSpec, Snowflake,
};

use self::{
    outgoing::Outgoing,
    service::{
        AUTO, KEY_SETTING, SERVICE_SETTING, TARGET, TARGET_SETTING, Translation, Translator,
        URL_SETTING, is_language_code,
    },
};
use crate::{bounded::Bounded, markdown, routes};

const TRANSLATE: &str = "Translate";
const HIDE: &str = "Hide Translation";
const SOURCE: &str = "source_language";
const AUTO_TRANSLATE: &str = "auto_translate";
const SEND_SOURCE: &str = "send_source_language";
const SEND_TARGET: &str = "send_target_language";
const TRANSLATION_TAG: &str = "translation";
const MAX_SHOWN: usize = 500;
const SUPPRESS_EMBEDS: u64 = 1 << 2;
const TRANSLATING: &str = "Translating…";
const UNAVAILABLE: &str =
    "Discord no longer has this message (it was deleted, or fetching it failed).";

static META: PluginMeta = PluginMeta {
    id: "translate",
    name: "Translate",
    description: "Adds Translate to every message's menu, showing the translation under it, and can translate what you send. The text goes to Google Translate (translate.googleapis.com), or to DeepL (api.deepl.com, or api-free.deepl.com for free keys) with your own key.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    settings: &[
        TARGET_SETTING,
        SettingSpec::text(
            SOURCE,
            "Language code of the messages you translate, or auto to detect it.",
            AUTO,
        ),
        SERVICE_SETTING,
        URL_SETTING,
        KEY_SETTING,
        SettingSpec::bool(
            AUTO_TRANSLATE,
            "Translate what you send before it goes. If the service fails or takes over four seconds, the message goes as you wrote it.",
            false,
        ),
        SettingSpec::text(
            SEND_SOURCE,
            "Language code you write in, or auto to detect it.",
            AUTO,
        )
        .requires(&[Condition::On(AUTO_TRANSLATE)]),
        SettingSpec::text(SEND_TARGET, "Language code to send in.", "en")
            .requires(&[Condition::On(AUTO_TRANSLATE)]),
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
    source: String,
    translator: Translator,
    outgoing: Outgoing,
    shown: Bounded<Snowflake, Shown>,
}

impl Default for Translate {
    fn default() -> Self {
        Self {
            target: "en".to_owned(),
            source: AUTO.to_owned(),
            translator: Translator::default(),
            outgoing: Outgoing::default(),
            shown: Bounded::new(MAX_SHOWN),
        }
    }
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
        if translation.is_already_in(&self.target) {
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
            Ok(response) => return Note::Remark(self.translator.refusal(response)),
            Err(error) => return Note::Remark(format!("Translating failed: {error}.")),
        };

        match response
            .json()
            .and_then(|answer| self.translator.parse(&answer))
        {
            Some(translation) => self.note_for(translation),
            None => Note::Remark(format!(
                "{} answered with nothing to show.",
                self.translator.name()
            )),
        }
    }
}

impl Plugin for Translate {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn configure(&mut self, settings: &PluginSettings) {
        self.target = settings.text(TARGET).trim().to_owned();
        self.source = settings.text(SOURCE).trim().to_owned();
        self.translator = Translator::configured(settings);
        self.outgoing = Outgoing {
            enabled: settings.bool(AUTO_TRANSLATE),
            source: settings.text(SEND_SOURCE).trim().to_owned(),
            target: settings.text(SEND_TARGET).trim().to_owned(),
        };
    }

    fn wants_request(&self, head: &RequestHead) -> bool {
        self.outgoing.enabled && routes::is_message_send(head)
    }

    fn on_request(&mut self, _context: HookContext<'_>, request: &mut RestRequest) -> RequestFlow {
        match self.outgoing.fetch(&self.translator, request) {
            Some(fetch) => RequestFlow::Fetch(vec![fetch]),
            None => RequestFlow::Forward,
        }
    }

    fn on_request_fetched(
        &mut self,
        _context: HookContext<'_>,
        request: &mut RestRequest,
        fetched: &[Fetched],
    ) -> RequestFlow {
        self.outgoing.apply(&self.translator, request, fetched);

        RequestFlow::Forward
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
        } else if self.source != AUTO && !is_language_code(&self.source) {
            Some(format!(
                "`{}` is not a language code; set Source language in Translate's settings.",
                self.source
            ))
        } else if !self.translator.is_ready() {
            Some("DeepL needs an API key; set it in Translate's settings.".to_owned())
        } else {
            None
        };

        if let Some(remark) = remark {
            self.annotate(context, invocation, message, Note::Remark(remark));

            return CommandReply::quiet().redrawing(located(message, invocation));
        }

        let fetch = self
            .translator
            .request(&self.source, &self.target, text)
            .tagged(TRANSLATION_TAG);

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
