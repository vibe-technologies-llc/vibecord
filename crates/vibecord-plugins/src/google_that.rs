use http::Method;
use serde_json::json;
use vibecord_plugin_api::{
    ChatCommand, ChatInvocation, ChatOption, ChatOptionKind, CommandReply, Fetch, Fetched,
    HookContext, Invocation, Options, Plugin, PluginMeta, PluginSettings, SettingSpec,
};

use crate::{
    encoding,
    search_engines::{QUERY_PLACEHOLDER, TEMPLATES},
};

const COMMAND: &str = "googlethat";
const QUERY: &str = "query";
const ENGINE: &str = "engine";
const GOOGLE: &str = "google";
const GOOGLE_TEMPLATE: &str = "https://www.google.com/search?q=%s";
const SEND_TAG: &str = "send";
const MESSAGE_LIMIT: usize = 2000;

const ENGINE_OPTIONS: Options = &[
    (GOOGLE, "Google"),
    ("duckduckgo", "DuckDuckGo"),
    ("brave", "Brave"),
    ("bing", "Bing"),
    ("startpage", "Startpage"),
    ("ecosia", "Ecosia"),
    ("kagi", "Kagi"),
    ("yahoo", "Yahoo"),
    ("yandex", "Yandex"),
    ("github", "GitHub"),
];

const ENGINE_CHOICES: &[&str] = &[
    GOOGLE,
    "duckduckgo",
    "brave",
    "bing",
    "startpage",
    "ecosia",
    "kagi",
    "yahoo",
    "yandex",
    "github",
];

static META: PluginMeta = PluginMeta {
    id: "google-that",
    name: "Google That",
    description: "Adds /googlethat, which posts a search link for what you type as your own message.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[],
    chat_commands: &[ChatCommand {
        name: COMMAND,
        description: "Post a search link in this channel as yourself",
        options: &[
            ChatOption {
                name: QUERY,
                description: "What to search for",
                kind: ChatOptionKind::Text,
                required: true,
            },
            ChatOption {
                name: ENGINE,
                description: "Search engine, instead of the one in the settings",
                kind: ChatOptionKind::Choice {
                    options: ENGINE_CHOICES,
                },
                required: false,
            },
        ],
    }],
    settings: &[SettingSpec::choice(
        ENGINE,
        "The search engine whose link /googlethat posts.",
        GOOGLE,
        ENGINE_OPTIONS,
    )],
};

#[derive(Default)]
pub struct GoogleThat {
    engine: String,
}

fn template_of(engine: &str) -> Option<&'static str> {
    if engine == GOOGLE {
        return Some(GOOGLE_TEMPLATE);
    }

    TEMPLATES
        .iter()
        .find(|(name, _)| *name == engine)
        .map(|(_, template)| *template)
}

impl Plugin for GoogleThat {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn configure(&mut self, settings: &PluginSettings) {
        self.engine = settings.text(ENGINE).to_owned();
    }

    fn on_chat_command(
        &mut self,
        _context: HookContext<'_>,
        invocation: &ChatInvocation<'_>,
    ) -> CommandReply {
        let query = invocation.text(QUERY).unwrap_or_default().trim();

        if query.is_empty() {
            return CommandReply::text("There is nothing to search for.");
        }

        let engine = invocation.text(ENGINE).unwrap_or(&self.engine);

        let Some(template) = template_of(engine) else {
            return CommandReply::text("There is no search engine by that name.");
        };

        let link = template.replacen(QUERY_PLACEHOLDER, &encoding::percent_encode(query), 1);

        if link.len() > MESSAGE_LIMIT {
            return CommandReply::text("That search is too long to post as a link.");
        }

        CommandReply::fetching(vec![
            Fetch::discord(
                Method::POST,
                format!("/channels/{}/messages", invocation.channel_id),
            )
            .json(json!({ "content": link }))
            .tagged(SEND_TAG),
        ])
    }

    fn on_fetched(
        &mut self,
        _context: HookContext<'_>,
        _invocation: Invocation<'_>,
        fetched: &[Fetched],
    ) -> CommandReply {
        match Fetched::tagged(fetched, SEND_TAG).map(|fetched| &fetched.result) {
            Some(Ok(response)) if response.is_success() => CommandReply::quiet(),
            Some(Ok(response)) => CommandReply::text(format!(
                "Discord refused the link (HTTP {}).",
                response.status
            )),
            Some(Err(error)) => CommandReply::text(format!("Sending the link failed: {error}.")),
            None => CommandReply::text("The link was never sent."),
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::Value;
    use vibecord_plugin_api::{FetchResponse, Session, Snowflake};

    use super::*;
    use crate::testing::{configured, context};

    fn run(plugin: &mut GoogleThat, options: &[(&str, &str)]) -> CommandReply {
        let session = Session::default();
        let options: Vec<(String, Value)> = options
            .iter()
            .map(|(name, value)| ((*name).to_owned(), json!(value)))
            .collect();

        plugin.on_chat_command(
            context(&session),
            &ChatInvocation {
                command: COMMAND,
                channel_id: Snowflake(50),
                guild_id: None,
                options: &options,
            },
        )
    }

    fn posted(reply: &CommandReply) -> Value {
        reply.fetches[0].body.clone().unwrap()["content"].clone()
    }

    #[test]
    fn the_link_of_the_chosen_engine_is_posted() {
        let mut default = configured(GoogleThat::default(), json!({}));
        let mut brave = configured(GoogleThat::default(), json!({ "engine": "brave" }));

        assert_eq!(
            posted(&run(&mut default, &[(QUERY, " a&b c ")])),
            json!("https://www.google.com/search?q=a%26b%20c")
        );
        assert_eq!(
            posted(&run(&mut brave, &[(QUERY, "x")])),
            json!("https://search.brave.com/search?q=x")
        );
        assert_eq!(
            posted(&run(&mut brave, &[(QUERY, "x"), (ENGINE, "kagi")])),
            json!("https://kagi.com/search?q=x")
        );
    }

    #[test]
    fn empty_unknown_and_overlong_searches_post_nothing() {
        let mut plugin = configured(GoogleThat::default(), json!({}));
        let long = "x".repeat(2000);

        for options in [
            vec![(QUERY, "  ")],
            vec![(QUERY, "x"), (ENGINE, "altavista")],
            vec![(QUERY, long.as_str())],
        ] {
            assert!(run(&mut plugin, &options).fetches.is_empty());
        }
    }

    #[test]
    fn a_sent_link_is_answered_quietly() {
        let session = Session::default();
        let mut plugin = configured(GoogleThat::default(), json!({}));

        let reply = run(&mut plugin, &[(QUERY, "x")]);

        let answer = |status| {
            vec![Fetched {
                fetch: reply.fetches[0].clone(),
                result: Ok(FetchResponse {
                    status,
                    content_type: None,
                    body: Vec::new(),
                }),
            }]
        };
        let invocation = ChatInvocation {
            command: COMMAND,
            channel_id: Snowflake(50),
            guild_id: None,
            options: &[],
        };

        assert_eq!(
            plugin.on_fetched(
                context(&session),
                Invocation::Chat(invocation),
                &answer(200)
            ),
            CommandReply::quiet()
        );
        assert!(
            plugin
                .on_fetched(
                    context(&session),
                    Invocation::Chat(invocation),
                    &answer(403)
                )
                .content
                .contains("403")
        );
    }

    #[test]
    fn every_engine_has_a_template_and_a_choice() {
        let values: Vec<_> = ENGINE_OPTIONS.iter().map(|(value, _)| *value).collect();

        assert_eq!(values, ENGINE_CHOICES);
        assert!(values.iter().all(|value| template_of(value).is_some()));
        assert_eq!(values.len(), TEMPLATES.len() + 1);
    }
}
