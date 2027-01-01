use std::cmp::Reverse;

use http::Method;
use serde_json::Value;
use vibecord_plugin_api::{
    ChatCommand, ChatInvocation, ChatOption, ChatOptionKind, CommandReply, Fetch, Fetched,
    HookContext, Invocation, Plugin, PluginMeta, Snowflake,
};
use vibecord_surface::Surface;

use crate::{markdown, target};

const SUMMARIES: &str = "summaries";
const CHANNEL: &str = "channel";
const SUMMARIES_TAG: &str = "summaries";
const CHANNEL_TAG: &str = "channel";
const MAX_REPLY_CHARS: usize = 3800;
const FOOTER_RESERVE: usize = 32;
const MAX_TOPIC_CHARS: usize = 100;
const MAX_SUMMARY_CHARS: usize = 400;
const UNREADABLE: &str = "Give the channel's id, mention or link.";
const UNSEEN: &str = "This channel has no summaries you can see.";
const UNASKED: &str = "Discord did not send the summaries. Try again.";
const NONE_YET: &str = "Discord has no summaries for this channel.";

static META: PluginMeta = PluginMeta {
    id: "summaries",
    name: "Summaries",
    description: "/summaries lists Discord's own AI summaries of a channel's conversations. Only \
                  servers with Discord's summaries feature have any.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[],
    chat_commands: &[ChatCommand {
        name: SUMMARIES,
        description: "List Discord's summaries of a channel",
        options: &[ChatOption {
            name: CHANNEL,
            description: "The channel's id, mention or link (this one if left out)",
            kind: ChatOptionKind::Text,
            required: false,
        }],
    }],
    settings: &[],
};

fn is_marked_unsafe(data: &Value) -> bool {
    data.get("unsafe").and_then(Value::as_bool) == Some(true)
}

struct Summary {
    start: Snowflake,
    topic: String,
    text: String,
    people: usize,
    messages: u64,
}

impl Summary {
    fn read(data: &Value) -> Option<Self> {
        let field = |key: &str, limit| {
            let words: Vec<&str> = data
                .get(key)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .split_whitespace()
                .collect();

            markdown::literal(&words.join(" "), limit)
        };
        let listed = |key: &str| data.get(key).and_then(Value::as_array).map_or(0, Vec::len);
        let counted = data.get("count").and_then(Value::as_u64);

        Some(Self {
            start: Snowflake::field(data, "start_id")?,
            topic: field("topic", MAX_TOPIC_CHARS),
            text: field("summ_short", MAX_SUMMARY_CHARS),
            people: listed("people"),
            messages: counted.unwrap_or_else(|| listed("message_ids") as u64),
        })
    }

    fn line(&self, link: &str) -> String {
        let people = match self.people {
            1 => "1 person".to_owned(),
            people => format!("{people} people"),
        };
        let messages = match self.messages {
            1 => "1 message".to_owned(),
            messages => format!("{messages} messages"),
        };

        format!(
            "**{}**: {} ({people}, {messages}) [first message]({link})",
            self.topic, self.text
        )
    }
}

fn listing(lines: &[String]) -> String {
    let mut answer = String::new();
    let mut length = 0;
    let mut shown = 0;

    for line in lines {
        let added = line.chars().count() + 1;

        if length + added > MAX_REPLY_CHARS - FOOTER_RESERVE {
            break;
        }

        if shown > 0 {
            answer.push('\n');
        }

        answer.push_str(line);
        length += added;
        shown += 1;
    }

    if shown < lines.len() {
        answer.push_str(&format!("\n-# {} more", lines.len() - shown));
    }

    answer
}

pub struct Summaries {
    link_hosts: Vec<String>,
    link_host: String,
}

impl Summaries {
    pub fn new(surface: &Surface) -> Self {
        Self {
            link_hosts: target::link_hosts(surface),
            link_host: surface.links.canonical.clone(),
        }
    }

    fn channel(&self, invocation: &ChatInvocation<'_>) -> Option<Snowflake> {
        match invocation.text(CHANNEL) {
            Some(text) => target::channel_reference(text, &self.link_hosts),
            None => Some(invocation.channel_id),
        }
    }
}

impl Plugin for Summaries {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn on_chat_command(
        &mut self,
        _context: HookContext<'_>,
        invocation: &ChatInvocation<'_>,
    ) -> CommandReply {
        let Some(channel) = self.channel(invocation) else {
            return CommandReply::text(UNREADABLE);
        };

        let mut fetches = vec![
            Fetch::discord(Method::GET, format!("/channels/{channel}/summaries"))
                .tagged(SUMMARIES_TAG),
        ];

        if channel != invocation.channel_id {
            fetches.push(
                Fetch::discord(Method::GET, format!("/channels/{channel}")).tagged(CHANNEL_TAG),
            );
        }

        CommandReply::fetching(fetches)
    }

    fn on_fetched(
        &mut self,
        _context: HookContext<'_>,
        invocation: Invocation<'_>,
        fetched: &[Fetched],
    ) -> CommandReply {
        let Invocation::Chat(invocation) = invocation else {
            return CommandReply::default();
        };
        let Some(channel) = self.channel(&invocation) else {
            return CommandReply::text(UNREADABLE);
        };

        let refused = fetched
            .iter()
            .filter_map(Fetched::response)
            .any(|response| matches!(response.status, 400 | 403 | 404));

        if refused {
            return CommandReply::text(UNSEEN);
        }

        let guild = if channel == invocation.channel_id {
            invocation.guild_id
        } else {
            let Some(data) = Fetched::tagged(fetched, CHANNEL_TAG).and_then(Fetched::success_json)
            else {
                return CommandReply::text(UNASKED);
            };

            Snowflake::field(&data, "guild_id")
        };

        let body = Fetched::tagged(fetched, SUMMARIES_TAG).and_then(Fetched::success_json);
        let Some(listed) = body
            .as_ref()
            .and_then(|body| body.get("summaries"))
            .and_then(Value::as_array)
        else {
            return CommandReply::text(UNASKED);
        };

        let mut summaries: Vec<Summary> = listed
            .iter()
            .filter(|data| !is_marked_unsafe(data))
            .filter_map(Summary::read)
            .collect();

        summaries.sort_by_key(|summary| Reverse(summary.start));

        if summaries.is_empty() {
            return CommandReply::text(NONE_YET);
        }

        let lines: Vec<String> = summaries
            .iter()
            .map(|summary| {
                summary.line(&target::message_link(
                    &self.link_host,
                    guild,
                    channel,
                    summary.start,
                ))
            })
            .collect();

        CommandReply::text(listing(&lines))
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use vibecord_plugin_api::{FetchResponse, FetchTarget, Session};

    use super::*;
    use crate::testing::{context, fetched};

    fn plugin() -> Summaries {
        Summaries::new(&Surface::default())
    }

    fn invocation(options: &[(String, Value)]) -> ChatInvocation<'_> {
        ChatInvocation {
            command: SUMMARIES,
            channel_id: Snowflake(5),
            guild_id: Some(Snowflake(7)),
            options,
        }
    }

    fn channel_option(value: &str) -> Vec<(String, Value)> {
        vec![(CHANNEL.to_owned(), json!(value))]
    }

    fn asked(options: &[(String, Value)]) -> CommandReply {
        plugin().on_chat_command(context(&Session::default()), &invocation(options))
    }

    fn routes(reply: &CommandReply) -> Vec<FetchTarget> {
        reply
            .fetches
            .iter()
            .map(|fetch| fetch.target.clone())
            .collect()
    }

    fn route(route: &str) -> FetchTarget {
        FetchTarget::Discord {
            route: route.into(),
        }
    }

    fn ok(fetch: Fetch, body: &Value) -> Fetched {
        Fetched {
            fetch,
            result: Ok(FetchResponse {
                status: 200,
                content_type: Some("application/json".into()),
                body: body.to_string().into_bytes(),
            }),
        }
    }

    fn answered(options: &[(String, Value)], bodies: &[Value]) -> String {
        let fetches = asked(options).fetches;

        assert_eq!(fetches.len(), bodies.len());

        let results: Vec<Fetched> = fetches
            .into_iter()
            .zip(bodies)
            .map(|(fetch, body)| ok(fetch, body))
            .collect();

        plugin()
            .on_fetched(
                context(&Session::default()),
                Invocation::Chat(invocation(options)),
                &results,
            )
            .content
    }

    fn summary(start: u64, topic: &str) -> Value {
        json!({
            "id": "1",
            "topic": topic,
            "summ_short": "People talked\nabout cats.",
            "message_ids": [start.to_string()],
            "people": ["2", "3"],
            "start_id": start.to_string(),
            "end_id": "999",
            "count": 4,
        })
    }

    #[test]
    fn the_current_or_the_named_channel_is_asked() {
        assert_eq!(routes(&asked(&[])), [route("/channels/5/summaries")]);

        for value in ["200", "<#200>", "https://discord.com/channels/7/200"] {
            assert_eq!(
                routes(&asked(&channel_option(value))),
                [route("/channels/200/summaries"), route("/channels/200")]
            );
        }

        let reply = asked(&channel_option("general"));

        assert!(reply.fetches.is_empty());
        assert_eq!(reply.content, UNREADABLE);
    }

    #[test]
    fn summaries_are_listed_newest_first_with_a_link() {
        let mut lone = summary(30, "*Dogs*");

        lone["people"] = json!(["2"]);
        lone["count"] = json!(1);

        assert_eq!(
            answered(&[], &[json!({ "summaries": [summary(10, "Cats"), lone] })]),
            "**\\*Dogs\\***: People talked about cats. (1 person, 1 message) \
             [first message](https://discord.com/channels/7/5/30)\n\
             **Cats**: People talked about cats. (2 people, 4 messages) \
             [first message](https://discord.com/channels/7/5/10)"
        );
    }

    #[test]
    fn summaries_discord_marks_unsafe_are_left_out() {
        let mut marked = summary(30, "Hidden");

        marked["unsafe"] = json!(true);

        let mixed = json!({ "summaries": [marked.clone(), summary(10, "Cats")] });
        let only_marked = json!({ "summaries": [marked] });

        assert!(!answered(&[], &[mixed]).contains("Hidden"));
        assert_eq!(answered(&[], &[only_marked]), NONE_YET);
    }

    #[test]
    fn a_named_channel_links_into_its_own_server() {
        let body = json!({ "summaries": [summary(10, "Cats")] });

        assert!(
            answered(
                &channel_option("200"),
                &[body.clone(), json!({ "guild_id": "8" })]
            )
            .ends_with("(https://discord.com/channels/8/200/10)")
        );
        assert!(
            answered(&channel_option("200"), &[body, json!({ "type": 1 })])
                .ends_with("(https://discord.com/channels/@me/200/10)")
        );
    }

    #[test]
    fn refusals_and_failures_say_which() {
        assert_eq!(answered(&[], &[json!({ "summaries": [] })]), NONE_YET);
        assert_eq!(answered(&[], &[json!({})]), UNASKED);

        for (status, expected) in [(400, UNSEEN), (403, UNSEEN), (404, UNSEEN), (500, UNASKED)] {
            let fetch = asked(&[]).fetches.remove(0);
            let reply = plugin().on_fetched(
                context(&Session::default()),
                Invocation::Chat(invocation(&[])),
                &[fetched(fetch, status)],
            );

            assert_eq!(reply.content, expected);
        }
    }

    #[test]
    fn a_long_list_is_cut_at_a_whole_line() {
        let listed: Vec<Value> = (1..=50)
            .map(|start| summary(start, &"topic ".repeat(30)))
            .collect();

        let answer = answered(&[], &[json!({ "summaries": listed })]);
        let lines: Vec<&str> = answer.lines().collect();
        let (footer, shown) = lines.split_last().unwrap();

        assert!(answer.chars().count() <= MAX_REPLY_CHARS);
        assert_eq!(*footer, format!("-# {} more", 50 - shown.len()));
        assert!(shown.iter().all(|line| line.ends_with(')')));
    }
}
