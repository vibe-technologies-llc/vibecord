use base64::{
    Engine,
    engine::general_purpose::{STANDARD, URL_SAFE_PAD_INDIFFERENT},
};
use serde_json::Value;
use vibecord_plugin_api::{
    CommandReply, HookContext, MessageCommand, MessageInvocation, Plugin, PluginMeta,
};

use crate::{markdown, target};

const DECODE: &str = "Decode Base64";
const MIN_RUN: usize = 8;
const MAX_RESULTS: usize = 10;
const NOTHING: &str = "No base64 text found in this message.";

static META: PluginMeta = PluginMeta {
    id: "base-decoder",
    name: "Base64 Decoder",
    description: "Adds Decode Base64 to the Apps menu, which shows the text hidden in a message's base64.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[MessageCommand {
        name: DECODE,
        description: "Decodes the base64 in the message.",
        icon: None,
    }],
    chat_commands: &[],
    settings: &[],
};

pub struct Base64Decoder;

fn in_alphabet(character: char) -> bool {
    character.is_ascii_alphanumeric() || matches!(character, '+' | '/' | '-' | '_' | '=')
}

fn decode(word: &str) -> Option<String> {
    if word.len() < MIN_RUN {
        return None;
    }

    let bytes = STANDARD
        .decode(word)
        .or_else(|_| URL_SAFE_PAD_INDIFFERENT.decode(word))
        .ok()?;
    let text = String::from_utf8(bytes).ok()?;

    let printable = !text.trim().is_empty()
        && text
            .chars()
            .all(|character| !character.is_control() || matches!(character, '\n' | '\r' | '\t'));

    printable.then_some(text)
}

fn decoded(content: &str) -> Vec<String> {
    content
        .split_whitespace()
        .map(|word| word.trim_matches(|character| !in_alphabet(character)))
        .filter_map(decode)
        .collect()
}

impl Plugin for Base64Decoder {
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
        let found = decoded(content);

        if found.is_empty() {
            return CommandReply::text(NOTHING);
        }

        let mut blocks: Vec<String> = found
            .iter()
            .take(MAX_RESULTS)
            .map(|text| markdown::code_block("", text))
            .collect();

        if found.len() > MAX_RESULTS {
            blocks.push(markdown::subtext(&format!(
                "{} more not shown",
                found.len() - MAX_RESULTS
            )));
        }

        CommandReply::text(blocks.join("\n"))
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use vibecord_plugin_api::{Session, Snowflake};

    use super::*;
    use crate::testing::context;

    fn run(content: &str) -> String {
        let session = Session::default();
        let message = json!({ "content": content });

        Base64Decoder
            .on_message_command(
                context(&session),
                &MessageInvocation {
                    command: DECODE,
                    message_id: Snowflake(1),
                    channel_id: Snowflake(2),
                    guild_id: None,
                    message: Some(&message),
                },
            )
            .content
    }

    #[test]
    fn a_padded_run_is_decoded() {
        assert_eq!(run("look: `dmliZWNvcmQ=`"), "```\nvibecord\n```");
    }

    #[test]
    fn missing_padding_is_taken_only_for_the_url_safe_alphabet() {
        assert_eq!(run("dmliZWNvcmQ"), "```\nvibecord\n```");
        assert_eq!(decode("Pj4+Pj4+Pj4"), None);
        assert_eq!(decode("Pj4-Pj4-Pj4"), Some(">>>>>>>>".to_owned()));
        assert_eq!(decode("Pj4+Pj4+Pj4="), Some(">>>>>>>>".to_owned()));
        assert_eq!(decode("dmliZWNvcmQ=="), None);
    }

    #[test]
    fn words_short_runs_and_binary_are_left_alone() {
        assert_eq!(run("Mentions are everywhere, aGk= /////w=="), NOTHING);
        assert_eq!(run("https://example.com/dmliZWNvcmQ="), NOTHING);
        assert_eq!(run(""), NOTHING);
    }

    #[test]
    fn fences_are_broken_and_results_are_capped() {
        let fence = STANDARD.encode("a ``` b");
        let many = "dmliZWNvcmQ= ".repeat(12);

        assert_eq!(run(&fence), "```\na `\u{200b}`` b\n```");
        assert_eq!(run(&many).matches("vibecord").count(), MAX_RESULTS);
        assert!(run(&many).ends_with("-# 2 more not shown"));
    }
}
