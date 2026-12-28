use std::{
    collections::HashSet,
    hash::{BuildHasher, RandomState},
};

use serde_json::Value;
use vibecord_plugin_api::{
    Dispatch, DispatchFlow, Effect, Fetch, Fetched, HookContext, Plugin, PluginMeta,
    PluginSettings, RequestHead, RestResponse, SettingSpec, Snowflake, Timestamp,
};

use crate::{
    background::{self, Lookups, Redraw, Settled, Waiting},
    carriers, markdown, prose, routes, terms,
    translate::{
        languages,
        service::{
            AUTO, KEY_SETTING, SERVICE_SETTING, TARGET, TARGET_SETTING, Translation, Translator,
            URL_SETTING, is_language_code,
        },
    },
    typed_send,
};

const SKIP_LANGUAGES: &str = "skip_languages";
const LIST_MODE: &str = "list_mode";
const CHANNELS: &str = "channels";
const SERVERS: &str = "servers";
const ONLY_LISTED: &str = "only";
const TAG: &str = "auto-translation";
const SUBTEXT_MARK: &str = "-# ";
const REMEMBERED_TEXTS: usize = 500;
const WAITING_MESSAGES: usize = 200;
const FETCHES_PER_MESSAGE: usize = 1;
const FETCHES_PER_PAGE: usize = 8;

static META: PluginMeta = PluginMeta {
    id: "auto-translate",
    name: "Auto Translate",
    description: "Translates others' messages as they arrive and shows the translation under them. Their text is sent to Google Translate (translate.googleapis.com), or to DeepL (api.deepl.com, or api-free.deepl.com for free keys) with your own key.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[],
    chat_commands: &[],
    settings: &[
        TARGET_SETTING,
        SERVICE_SETTING,
        URL_SETTING,
        KEY_SETTING,
        SettingSpec::text(
            SKIP_LANGUAGES,
            "Language codes not to translate, separated by commas. The target language never is.",
            "",
        ),
        SettingSpec::choice(
            LIST_MODE,
            "What the lists below do: leave the listed channels and servers out, or translate only them.",
            "ignore",
            &[("ignore", "Ignore these"), (ONLY_LISTED, "Only these")],
        ),
        SettingSpec::text(CHANNELS, "Ids of channels, separated by commas.", ""),
        SettingSpec::text(SERVERS, "Ids of servers, separated by commas.", ""),
    ],
};

#[derive(Clone, Debug, Default, PartialEq)]
struct Chosen {
    target: String,
    translator: Translator,
    skipped: Vec<String>,
    only_listed: bool,
    channels: HashSet<Snowflake>,
    servers: HashSet<Snowflake>,
}

impl Chosen {
    fn covers(&self, context: HookContext<'_>, message: &Value) -> bool {
        let channel = Snowflake::field(message, "channel_id");
        let guild = Snowflake::field(message, "guild_id")
            .or_else(|| channel.and_then(|channel| context.session.guild_of_channel(channel)));
        let listed = channel.is_some_and(|channel| self.channels.contains(&channel))
            || guild.is_some_and(|guild| self.servers.contains(&guild));

        listed == self.only_listed
    }

    fn wanted(&self, translation: Translation) -> Option<Translation> {
        let skipped = self
            .skipped
            .iter()
            .chain([&self.target])
            .any(|language| translation.is_already_in(language));

        (!skipped).then_some(translation)
    }
}

pub struct AutoTranslate {
    chosen: Chosen,
    hasher: RandomState,
    cache: Lookups<u64, Option<Translation>>,
    waiting: Waiting<u64>,
    generation: u64,
    effects: Vec<Effect>,
}

impl Default for AutoTranslate {
    fn default() -> Self {
        Self {
            chosen: Chosen::default(),
            hasher: RandomState::new(),
            cache: Lookups::new(REMEMBERED_TEXTS),
            waiting: Waiting::new(WAITING_MESSAGES),
            generation: 0,
            effects: Vec::new(),
        }
    }
}

fn translatable(context: HookContext<'_>, message: &Value) -> Option<String> {
    let own = carriers::author_of(message).is_some_and(|author| context.session.is_self(author));

    if own || typed_send::is_ephemeral(message) {
        return None;
    }

    let content = message.get("content")?.as_str()?;
    let text = content
        .lines()
        .filter(|line| !line.starts_with(SUBTEXT_MARK))
        .collect::<Vec<_>>()
        .join("\n");
    let has_words = prose::segments(&text).iter().any(|segment| {
        matches!(segment, prose::Segment::Prose(prose) if prose.chars().any(char::is_alphabetic))
    });

    (has_words && !prose::is_command_like(&text)).then_some(text)
}

fn draw(message: &mut Value, translation: &Translation) {
    let caption = match &translation.source {
        Some(source) => format!("Translated from {}", languages::name(source)),
        None => "Translated".to_owned(),
    };
    let block = markdown::subtext(&format!("{}\n{caption}", translation.text));

    let Some(content) = message.get("content").and_then(Value::as_str) else {
        return;
    };

    if !content.ends_with(&block) {
        message["content"] = Value::String(format!("{content}\n{block}"));
    }
}

impl AutoTranslate {
    fn tag(&self, key: u64) -> String {
        format!("{TAG}:{}:{key}", self.generation)
    }

    fn key_of(&self, fetch: &Fetch) -> Option<u64> {
        let (generation, key) = fetch
            .tag
            .strip_prefix(TAG)?
            .strip_prefix(':')?
            .split_once(':')?;

        (generation.parse() == Ok(self.generation)).then(|| key.parse().ok())?
    }

    fn observe(
        &mut self,
        context: HookContext<'_>,
        message: &mut Value,
        budget: &mut usize,
        now: Timestamp,
    ) -> Option<Fetch> {
        let id = Snowflake::field(message, "id")?;

        message.get("content")?;
        self.waiting.remove(id);

        if !self.chosen.covers(context, message) {
            return None;
        }

        let text = translatable(context, message)?;
        let key = self.hasher.hash_one(&text);

        match self.cache.known(&key) {
            Some(Some(translation)) => {
                draw(message, translation);
                None
            }

            Some(None) => None,

            None => {
                self.waiting.insert(id, message.clone(), key);

                self.cache.ask(key, now, budget).then(|| {
                    self.chosen
                        .translator
                        .request(AUTO, &self.chosen.target, &text)
                        .tagged(self.tag(key))
                })
            }
        }
    }

    fn is_usable(&self) -> bool {
        self.chosen.translator.is_ready() && is_language_code(&self.chosen.target)
    }
}

impl Plugin for AutoTranslate {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn configure(&mut self, settings: &PluginSettings) {
        let chosen = Chosen {
            target: settings.text(TARGET).trim().to_owned(),
            translator: Translator::configured(settings),
            skipped: terms::words(settings.text(SKIP_LANGUAGES))
                .into_iter()
                .map(str::to_owned)
                .collect(),
            only_listed: settings.text(LIST_MODE) == ONLY_LISTED,
            channels: terms::ids(settings.text(CHANNELS)),
            servers: terms::ids(settings.text(SERVERS)),
        };

        if chosen == self.chosen {
            return;
        }

        self.chosen = chosen;
        self.cache.clear();
        self.waiting.clear();
        self.generation += 1;
    }

    fn take_effects(&mut self) -> Vec<Effect> {
        std::mem::take(&mut self.effects)
    }

    fn wants_dispatch(&self, name: &str) -> bool {
        self.is_usable() && (carriers::is_message_event(name) || name == "MESSAGE_DELETE")
    }

    fn on_dispatch(&mut self, context: HookContext<'_>, event: &mut Dispatch) -> DispatchFlow {
        if event.name == "MESSAGE_DELETE" {
            if let Some(id) = Snowflake::field(&event.data, "id") {
                self.waiting.remove(id);
            }

            return DispatchFlow::Forward;
        }

        let mut budget = FETCHES_PER_MESSAGE;

        let fetch = self.observe(context, &mut event.data, &mut budget, context.now);

        background::queue(&mut self.effects, fetch.into_iter().collect());

        DispatchFlow::Forward
    }

    fn wants_response(&self, head: &RequestHead) -> bool {
        self.is_usable() && routes::is_message_list(head)
    }

    fn on_response(
        &mut self,
        context: HookContext<'_>,
        head: &RequestHead,
        response: &mut RestResponse,
    ) {
        let channel = routes::channel_of(head);
        let mut budget = FETCHES_PER_PAGE;
        let mut fetches = Vec::new();

        for message in carriers::page_messages(response) {
            if let Some(channel) = channel
                && message.get("channel_id").is_none()
                && let Some(message) = message.as_object_mut()
            {
                message.insert("channel_id".to_owned(), channel.json());
            }

            fetches.extend(self.observe(context, message, &mut budget, context.now));
        }

        background::queue(&mut self.effects, fetches);
    }

    fn on_background_fetched(
        &mut self,
        _context: HookContext<'_>,
        fetched: &[Fetched],
    ) -> Vec<Dispatch> {
        for item in fetched {
            let Some(key) = self.key_of(&item.fetch) else {
                continue;
            };

            match self.cache.settle(&key, item) {
                Settled::Retry => {}

                Settled::Found(answer) => {
                    let translation = self
                        .chosen
                        .translator
                        .parse(&answer)
                        .and_then(|translation| self.chosen.wanted(translation));

                    self.cache.remember(key, translation);
                }

                Settled::Refused => self.cache.remember(key, None),
            }
        }

        let cache = &self.cache;

        self.waiting.advance(|seen| match cache.known(&seen.about) {
            None => Redraw::Leave,
            Some(None) => Redraw::Finish(None),

            Some(Some(translation)) => {
                let mut message = seen.message.clone();

                draw(&mut message, translation);

                Redraw::Finish(Some(message))
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use http::Method;
    use serde_json::json;
    use vibecord_plugin_api::{FetchResponse, Session};

    use super::*;
    use crate::testing::{configured, context, fetches, head, reconfigure};

    fn session() -> Session {
        Session {
            user_id: Some(Snowflake(1)),
            ..Session::default()
        }
    }

    fn plugin(settings: Value) -> AutoTranslate {
        configured(AutoTranslate::default(), settings)
    }

    fn message(id: &str, author: &str, content: &str) -> Value {
        json!({ "id": id, "channel_id": "50", "author": { "id": author }, "content": content })
    }

    fn arrives(plugin: &mut AutoTranslate, data: Value) -> Value {
        let session = session();
        let mut event = Dispatch::new("MESSAGE_CREATE", Some(1), data);

        plugin.on_dispatch(context(&session), &mut event);

        event.data
    }

    fn answered(fetch: &Fetch, status: u16, language: &str) -> Fetched {
        Fetched {
            fetch: fetch.clone(),
            result: Ok(FetchResponse {
                status,
                content_type: Some("application/json".into()),
                body: json!([[["Hello", "Hallo"]], null, language])
                    .to_string()
                    .into_bytes(),
            }),
        }
    }

    fn settle(plugin: &mut AutoTranslate, results: &[Fetched]) -> Vec<Dispatch> {
        let session = session();

        plugin.on_background_fetched(context(&session), results)
    }

    #[test]
    fn a_german_message_gets_its_english_subtext_once() {
        let mut plugin = plugin(json!({}));

        arrives(&mut plugin, message("5", "8", "Hallo"));

        let asked = fetches(&mut plugin);
        let updates = settle(&mut plugin, &[answered(&asked[0], 200, "de")]);
        let drawn = "Hallo\n-# Hello\n-# Translated from German";

        assert_eq!(asked.len(), 1);
        assert_eq!(updates.len(), 1);
        assert_eq!(updates[0].name, "MESSAGE_UPDATE");
        assert_eq!(updates[0].data["content"], json!(drawn));

        let again = arrives(&mut plugin, updates[0].data.clone());

        assert_eq!(again["content"], json!(drawn));
        assert!(fetches(&mut plugin).is_empty());
    }

    #[test]
    fn own_skipped_and_wordless_messages_stay_put() {
        let mut plugin = plugin(json!({ "skip_languages": "de, fr" }));

        arrives(&mut plugin, message("1", "1", "Hallo"));
        arrives(
            &mut plugin,
            message("2", "8", "<@5> https://example.org :)"),
        );
        arrives(&mut plugin, message("3", "8", "!play"));

        assert!(fetches(&mut plugin).is_empty());

        arrives(&mut plugin, message("4", "8", "Hallo"));

        let asked = fetches(&mut plugin);

        assert!(settle(&mut plugin, &[answered(&asked[0], 200, "de")]).is_empty());
        assert!(settle(&mut plugin, &[answered(&asked[0], 200, "en")]).is_empty());
    }

    #[test]
    fn lists_narrow_what_is_translated() {
        let mut only = plugin(json!({ "list_mode": "only", "channels": "51" }));
        let mut except = plugin(json!({ "channels": "50" }));

        arrives(&mut only, message("1", "8", "Hallo"));
        arrives(&mut except, message("1", "8", "Hallo"));

        assert!(fetches(&mut only).is_empty());
        assert!(fetches(&mut except).is_empty());
    }

    #[test]
    fn a_busy_service_is_asked_again_and_a_settings_change_drops_late_answers() {
        let mut plugin = plugin(json!({}));

        arrives(&mut plugin, message("1", "8", "Hallo"));

        let asked = fetches(&mut plugin);

        assert!(settle(&mut plugin, &[answered(&asked[0], 429, "de")]).is_empty());

        arrives(&mut plugin, message("2", "8", "Hallo"));

        let asked = fetches(&mut plugin);

        assert_eq!(asked.len(), 1);

        reconfigure(&mut plugin, json!({ "target_language": "fr" }));

        assert!(settle(&mut plugin, &[answered(&asked[0], 200, "de")]).is_empty());
    }

    #[test]
    fn a_page_is_translated_within_its_budget() {
        let session = session();
        let mut plugin = plugin(json!({}));
        let listing = head(Method::GET, "/api/v9/channels/50/messages");
        let page: Vec<Value> = (0..12)
            .map(|index| message(&index.to_string(), "8", &format!("Hallo {index}")))
            .collect();
        let mut response = RestResponse {
            status: 200,
            body: Some(Value::Array(page)),
        };

        plugin.on_response(context(&session), &listing, &mut response);

        assert_eq!(fetches(&mut plugin).len(), FETCHES_PER_PAGE);
    }

    #[test]
    fn deepl_without_a_key_does_nothing() {
        let plugin = plugin(json!({ "service": "deepl" }));

        assert!(!plugin.wants_dispatch("MESSAGE_CREATE"));
    }
}
