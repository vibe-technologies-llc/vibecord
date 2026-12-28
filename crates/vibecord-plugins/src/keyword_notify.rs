use std::{
    collections::{HashSet, VecDeque},
    mem,
};

use regex::Regex;
use serde_json::Value;
use vibecord_plugin_api::{
    ChatCommand, ChatInvocation, CommandReply, Dispatch, DispatchFlow, Effect, HookContext, Plugin,
    PluginMeta, PluginSettings, SettingSpec, Snowflake, Timestamp, TimestampStyle,
};
use vibecord_surface::Surface;

use crate::{
    markdown,
    message_notice::{self, Incoming, Names},
    terms,
};

const KEYWORDS: &str = "keywords";
const REGEX: &str = "regex";
const IGNORE_CASE: &str = "ignore_case";
const IGNORE_SERVERS: &str = "ignore_servers";
const IGNORE_CHANNELS: &str = "ignore_channels";
const IGNORE_USERS: &str = "ignore_users";
const CREATE: &str = "MESSAGE_CREATE";
const LOG: &str = "keyword-log";
const MAX_MATCHES: usize = 100;
const MAX_REPLY_CHARS: usize = 4000;

static META: PluginMeta = PluginMeta {
    id: "keyword-notify",
    name: "Keyword Notify",
    description: "Shows a desktop notification for messages with your keywords and lists the \
                  latest matches with /keyword-log. Discord's own notifications still fire.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[],
    chat_commands: &[ChatCommand {
        name: LOG,
        description: "List the messages that matched your keywords, newest first",
        options: &[],
    }],
    settings: &[
        SettingSpec::text(
            KEYWORDS,
            "Words to look for, separated by commas, or one pattern when regex is on.",
            "",
        ),
        SettingSpec::bool(
            REGEX,
            "Read the whole text as one regular expression.",
            false,
        ),
        SettingSpec::bool(IGNORE_CASE, "Match whatever the letter case.", true),
        SettingSpec::text(
            IGNORE_SERVERS,
            "Server ids to ignore, separated by commas.",
            "",
        ),
        SettingSpec::text(
            IGNORE_CHANNELS,
            "Channel ids to ignore, separated by commas.",
            "",
        ),
        SettingSpec::text(IGNORE_USERS, "User ids to ignore, separated by commas.", ""),
    ],
};

struct Match {
    at: Timestamp,
    title: String,
    body: String,
    link: String,
}

pub struct KeywordNotify {
    link_host: String,
    source: (String, bool, bool),
    pattern: Option<Regex>,
    ignored_servers: HashSet<Snowflake>,
    ignored_channels: HashSet<Snowflake>,
    ignored_users: HashSet<Snowflake>,
    names: Names,
    matches: VecDeque<Match>,
    effects: Vec<Effect>,
}

impl KeywordNotify {
    pub fn new(surface: &Surface) -> Self {
        Self {
            link_host: surface.links.canonical.clone(),
            source: Default::default(),
            pattern: None,
            ignored_servers: HashSet::new(),
            ignored_channels: HashSet::new(),
            ignored_users: HashSet::new(),
            names: Names::default(),
            matches: VecDeque::new(),
            effects: Vec::new(),
        }
    }

    fn matches(&self, incoming: &Incoming<'_>) -> bool {
        let Some(pattern) = &self.pattern else {
            return false;
        };

        let ignored = self.ignored_users.contains(&incoming.author)
            || self.ignored_channels.contains(&incoming.channel)
            || incoming
                .guild
                .is_some_and(|guild| self.ignored_servers.contains(&guild));

        let forwarded = incoming
            .message
            .get("message_snapshots")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|snapshot| snapshot.pointer("/message/content"))
            .filter_map(Value::as_str);

        !ignored
            && std::iter::once(incoming.content())
                .chain(forwarded)
                .any(|content| !content.is_empty() && pattern.is_match(content))
    }

    fn record(&mut self, incoming: &Incoming<'_>, now: Timestamp) {
        let notice = incoming.notice(&self.names);
        let place = incoming
            .guild
            .map_or_else(|| "@me".to_owned(), |guild| guild.to_string());
        let message = Snowflake::field(incoming.message, "id")
            .map_or_else(String::new, |id| format!("/{id}"));

        self.matches.push_front(Match {
            at: now,
            title: notice.title.clone(),
            body: notice.body.clone(),
            link: format!(
                "https://{}/channels/{place}/{}{message}",
                self.link_host, incoming.channel
            ),
        });
        self.matches.truncate(MAX_MATCHES);
        self.effects.push(Effect::Notify(notice));
    }

    fn log(&self) -> String {
        let mut reply = String::new();
        let mut length = 0;

        for found in &self.matches {
            let entry = format!(
                "{} **{}** · [jump](<{}>)\n{}",
                found.at.markdown(TimestampStyle::Relative),
                found.title,
                found.link,
                markdown::subtext(&markdown::escape_fences(&found.body)),
            );
            let added = entry.chars().count() + usize::from(!reply.is_empty());

            if length + added > MAX_REPLY_CHARS {
                break;
            }

            if !reply.is_empty() {
                reply.push('\n');
            }

            reply.push_str(&entry);
            length += added;
        }

        if reply.is_empty() {
            "Nothing has matched your keywords since Discord started.".to_owned()
        } else {
            reply
        }
    }
}

impl Plugin for KeywordNotify {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn configure(&mut self, settings: &PluginSettings) {
        let source = (
            settings.text(KEYWORDS).to_owned(),
            settings.bool(REGEX),
            settings.bool(IGNORE_CASE),
        );

        self.ignored_servers = terms::ids(settings.text(IGNORE_SERVERS));
        self.ignored_channels = terms::ids(settings.text(IGNORE_CHANNELS));
        self.ignored_users = terms::ids(settings.text(IGNORE_USERS));

        if source == self.source {
            return;
        }

        let (text, is_regex, ignore_case) = &source;

        self.pattern = if !is_regex {
            terms::whole_words(&terms::words(text), *ignore_case)
        } else if text.is_empty() {
            None
        } else {
            terms::pattern(text, *ignore_case)
                .inspect_err(|error| {
                    tracing::warn!(%error, "keyword notify pattern is invalid and matches nothing");
                })
                .ok()
        };
        self.source = source;
    }

    fn take_effects(&mut self) -> Vec<Effect> {
        mem::take(&mut self.effects)
    }

    fn wants_dispatch(&self, name: &str) -> bool {
        self.pattern.is_some() && (name == CREATE || message_notice::NAME_EVENTS.contains(&name))
    }

    fn on_dispatch(&mut self, context: HookContext<'_>, event: &mut Dispatch) -> DispatchFlow {
        self.names.observe(event);

        if event.is(CREATE)
            && let Some(incoming) = message_notice::incoming(context.session, &event.data)
            && self.matches(&incoming)
        {
            self.record(&incoming, context.now);
        }

        DispatchFlow::Forward
    }

    fn on_chat_command(
        &mut self,
        _context: HookContext<'_>,
        _invocation: &ChatInvocation<'_>,
    ) -> CommandReply {
        CommandReply::text(self.log())
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use vibecord_plugin_api::Session;

    use super::*;
    use crate::testing::{configured, context, notices};

    fn plugin(overrides: Value) -> KeywordNotify {
        configured(KeywordNotify::new(&Surface::default()), overrides)
    }

    fn receive(plugin: &mut KeywordNotify, author: &str, content: &str) {
        let session = Session {
            user_id: Some(Snowflake(1)),
            ..Session::default()
        };
        let data = json!({
            "id": "900", "channel_id": "50", "guild_id": "60",
            "author": { "id": author, "username": "kim" }, "content": content,
        });

        plugin.on_dispatch(context(&session), &mut Dispatch::new(CREATE, None, data));
    }

    fn log(plugin: &mut KeywordNotify) -> String {
        let session = Session::default();
        let invocation = ChatInvocation {
            command: LOG,
            channel_id: Snowflake(1),
            guild_id: None,
            options: &[],
        };

        plugin
            .on_chat_command(context(&session), &invocation)
            .content
    }

    #[test]
    fn a_matching_message_gives_a_notice_and_appears_in_the_log() {
        let mut plugin = plugin(json!({ "keywords": "cat" }));

        receive(&mut plugin, "8", "concatenate");
        receive(&mut plugin, "1", "my cat");

        assert!(notices(&mut plugin).is_empty());

        receive(&mut plugin, "8", "a CAT sat");

        assert_eq!(notices(&mut plugin)[0].body, "a CAT sat");
        assert!(log(&mut plugin).contains("[jump](<https://discord.com/channels/60/50/900>)"));
        assert!(log(&mut plugin).contains("-# a CAT sat"));
    }

    #[test]
    fn ignore_lists_and_regex_and_case_are_honoured() {
        for ignored in [
            json!({ "ignore_users": "8" }),
            json!({ "ignore_channels": "50" }),
            json!({ "ignore_servers": "60" }),
        ] {
            let mut settings = json!({ "keywords": "cat" });

            settings
                .as_object_mut()
                .unwrap()
                .extend(ignored.as_object().unwrap().clone());

            let mut plugin = plugin(settings);

            receive(&mut plugin, "8", "cat");

            assert!(notices(&mut plugin).is_empty());
        }

        let mut plugin = plugin(json!({ "keywords": "c.t$", "regex": true, "ignore_case": false }));

        receive(&mut plugin, "8", "CUT");
        receive(&mut plugin, "8", "cut");

        assert_eq!(notices(&mut plugin).len(), 1);
    }

    #[test]
    fn the_log_is_newest_first_and_bounded() {
        let mut plugin = plugin(json!({ "keywords": "cat" }));

        for number in 0..150 {
            receive(
                &mut plugin,
                "8",
                &format!("cat {number} {}", "x".repeat(150)),
            );
        }

        let reply = log(&mut plugin);

        assert_eq!(plugin.matches.len(), MAX_MATCHES);
        assert!(reply.chars().count() <= MAX_REPLY_CHARS);
        assert!(reply.find("cat 149 ").unwrap() < reply.find("cat 148 ").unwrap());
    }

    #[test]
    fn a_broken_pattern_matches_nothing() {
        let mut plugin = plugin(json!({ "keywords": "(", "regex": true }));

        assert!(!plugin.wants_dispatch(CREATE));
        assert!(log(&mut plugin).starts_with("Nothing"));
    }
}
