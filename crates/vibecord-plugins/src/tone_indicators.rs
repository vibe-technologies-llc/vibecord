use serde_json::Value;
use vibecord_plugin_api::{
    CommandReply, HookContext, MessageCommand, MessageInvocation, Plugin, PluginMeta,
};

use crate::target;

const TONE_INDICATORS: &str = "Tone Indicators";
const NONE_FOUND: &str = "This message has no tone indicators vibecord knows.";
const OPENERS: &[char] = &['(', '[', '{', '"', '\'', '*', '_', '~', '|', '“', '‘'];
const CLOSERS: &[char] = &[
    ')', ']', '}', '"', '\'', '*', '_', '~', '|', '”', '’', '.', ',', '!', '?', ':', ';', '…',
];

static META: PluginMeta = PluginMeta {
    id: "tone-indicators",
    name: "Tone Indicators",
    description: "Adds Tone Indicators to the Apps menu: what the /j, /srs or /lh in a message mean.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[MessageCommand {
        name: TONE_INDICATORS,
        description: "Explains the tone indicators in the message.",
        icon: None,
    }],
    chat_commands: &[],
    settings: &[],
};

struct Indicator {
    names: &'static [&'static str],
    meaning: &'static str,
}

const fn indicator(names: &'static [&'static str], meaning: &'static str) -> Indicator {
    Indicator { names, meaning }
}

const INDICATORS: &[Indicator] = &[
    indicator(&["j", "jk", "joking"], "joking"),
    indicator(&["hj"], "half joking"),
    indicator(&["s", "sarc", "sarcasm", "sarcastic"], "sarcastic"),
    indicator(&["srs", "serious"], "serious"),
    indicator(&["hsrs"], "half serious"),
    indicator(&["nsrs"], "not serious"),
    indicator(&["lh", "lighthearted"], "light-hearted"),
    indicator(&["g", "gen", "genuine"], "genuine"),
    indicator(&["gq", "genq"], "genuine question"),
    indicator(&["i", "ironic"], "ironic"),
    indicator(&["nm"], "not mad"),
    indicator(&["lu"], "a little upset"),
    indicator(&["nbh"], "directed at nobody here"),
    indicator(&["nbr"], "not being rude"),
    indicator(&["ay"], "directed at you"),
    indicator(&["nay"], "not directed at you"),
    indicator(&["nf"], "not forced, no need to reply"),
    indicator(&["nv"], "not venting"),
    indicator(&["p", "platonic"], "platonic"),
    indicator(&["r", "romantic"], "romantic"),
    indicator(
        &["a", "alterous"],
        "alterous, between platonic and romantic",
    ),
    indicator(&["x", "sx"], "sexual intent"),
    indicator(&["nx", "nsx"], "no sexual intent"),
    indicator(&["t", "teasing"], "teasing"),
    indicator(&["m", "metaphorically"], "metaphorically"),
    indicator(&["li", "literally"], "literally"),
    indicator(&["hyp", "hyperbole"], "hyperbole"),
    indicator(&["ex", "exaggeration"], "exaggeration"),
    indicator(&["rh", "rt", "rhetorical"], "rhetorical question"),
    indicator(&["pos", "pc"], "positive connotation"),
    indicator(&["neg", "nc"], "negative connotation"),
    indicator(&["neu"], "neutral connotation"),
    indicator(&["ij"], "inside joke"),
    indicator(&["ref", "reference"], "a reference"),
    indicator(&["q", "quote"], "a quote"),
    indicator(&["ly", "lyr", "lyrics"], "song lyrics"),
    indicator(&["c", "copypasta"], "copypasta"),
    indicator(&["f", "fake"], "fake"),
    indicator(&["th", "threat"], "a threat"),
    indicator(&["cb", "clickbait"], "clickbait"),
    indicator(&["info"], "informative"),
];

fn without_code(text: &str) -> String {
    let mut plain = String::with_capacity(text.len());
    let mut rest = text;

    while let Some(start) = rest.find('`') {
        let opened = &rest[start..];
        let ticks = opened.len() - opened.trim_start_matches('`').len();

        let (fence, body) = opened.split_at(ticks);

        plain.push_str(&rest[..start]);

        match closing(body, ticks) {
            Some(end) => {
                plain.push(' ');
                rest = &body[end..];
            }

            None => {
                plain.push_str(fence);
                rest = body;
            }
        }
    }

    plain.push_str(rest);
    plain
}

fn closing(body: &str, ticks: usize) -> Option<usize> {
    let mut from = 0;

    while let Some(found) = body[from..].find('`') {
        let start = from + found;
        let run = body[start..].len() - body[start..].trim_start_matches('`').len();

        if run == ticks {
            return Some(start + run);
        }

        from = start + run;
    }

    None
}

fn without_masked_links(text: &str) -> String {
    let mut plain = String::with_capacity(text.len());
    let mut rest = text;

    while let Some(middle) = rest.find("](") {
        let opened = rest[..middle].rfind('[');
        let closed = rest[middle..].find(')');

        match (opened, closed) {
            (Some(start), Some(end)) => {
                plain.push_str(&rest[..start]);
                plain.push(' ');
                rest = &rest[middle + end + 1..];
            }

            _ => {
                plain.push_str(&rest[..middle + 2]);
                rest = &rest[middle + 2..];
            }
        }
    }

    plain.push_str(rest);
    plain
}

fn indicated(word: &str) -> Option<(String, &'static Indicator)> {
    let name = word
        .trim_start_matches(OPENERS)
        .trim_end_matches(CLOSERS)
        .strip_prefix('/')?
        .to_ascii_lowercase();
    let found = INDICATORS
        .iter()
        .find(|indicator| indicator.names.contains(&name.as_str()))?;

    Some((name, found))
}

fn explained(content: &str) -> Vec<String> {
    let plain = without_masked_links(&without_code(content));
    let mut seen: Vec<&str> = Vec::new();
    let mut lines = Vec::new();

    for (name, indicator) in plain.split_whitespace().filter_map(indicated) {
        if !seen.contains(&indicator.meaning) {
            seen.push(indicator.meaning);
            lines.push(format!("`/{name}`: {}", indicator.meaning));
        }
    }

    lines
}

pub struct ToneIndicators;

impl Plugin for ToneIndicators {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn on_message_command(
        &mut self,
        _context: HookContext<'_>,
        invocation: &MessageInvocation<'_>,
    ) -> CommandReply {
        let Some(message) = invocation.message else {
            return CommandReply::text(target::UNAVAILABLE);
        };

        let content = message
            .get("content")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let lines = explained(content);

        CommandReply::text(if lines.is_empty() {
            NONE_FOUND.to_owned()
        } else {
            lines.join("\n")
        })
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use vibecord_plugin_api::{Session, Snowflake};

    use super::*;
    use crate::testing::context;

    fn answer(message: Option<&Value>) -> CommandReply {
        ToneIndicators.on_message_command(
            context(&Session::default()),
            &MessageInvocation {
                command: TONE_INDICATORS,
                message_id: Snowflake(1),
                channel_id: Snowflake(2),
                guild_id: None,
                message,
            },
        )
    }

    fn read(content: &str) -> String {
        let message = json!({ "content": content });

        answer(Some(&message)).content
    }

    #[test]
    fn indicators_are_listed_once_in_the_order_written() {
        assert_eq!(
            read("sure /SRS but also /jk, and (/lh) /j /s."),
            "`/srs`: serious\n`/jk`: joking\n`/lh`: light-hearted\n`/s`: sarcastic"
        );
    }

    #[test]
    fn words_that_only_look_like_indicators_are_not_read() {
        for content in [
            "",
            "no tone here",
            "/usr/j and /j/s and a/j and j/",
            "see /j.txt or /jx or /nm-1",
            "https://example.com/j <https://example.com/s>",
            "[read /j](https://example.com) here",
            "`/j` and ``a ` /s`` and\n```\n/srs\n```",
            "</j> <@1>",
        ] {
            assert_eq!(read(content), NONE_FOUND, "{content}");
        }

        assert_eq!(read("a lone ` then /j"), "`/j`: joking");
    }

    #[test]
    fn a_missing_message_says_so_without_a_fetch() {
        let reply = answer(None);

        assert_eq!(reply.content, target::UNAVAILABLE);
        assert!(reply.fetches.is_empty());
    }

    #[test]
    fn no_name_stands_for_two_meanings() {
        let mut names: Vec<&str> = INDICATORS
            .iter()
            .flat_map(|indicator| indicator.names)
            .copied()
            .collect();

        let listed = names.len();

        names.sort_unstable();
        names.dedup();

        assert_eq!(names.len(), listed);
    }
}
