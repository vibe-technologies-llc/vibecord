use serde_json::Value;
use vibecord_plugin_api::{
    CommandReply, HookContext, MessageCommand, MessageInvocation, Plugin, PluginMeta,
};

use crate::markdown;

const VIEW_RAW: &str = "View Raw";
const VIEW_JSON: &str = "View JSON";
const UNAVAILABLE: &str =
    "Discord no longer has this message (it was deleted, or fetching it failed).";

static META: PluginMeta = PluginMeta {
    id: "view-raw",
    name: "View Raw",
    description: "Adds View Raw and View JSON to the Apps menu of every message.",
    authors: &["vibecord"],
    enabled_by_default: true,
    required: false,
    settings: &[],
    message_commands: &[
        MessageCommand {
            name: VIEW_RAW,
            description: "Shows the message's markdown source.",
            icon: None,
        },
        MessageCommand {
            name: VIEW_JSON,
            description: "Shows the message object Discord sent.",
            icon: None,
        },
    ],
    chat_commands: &[],
};

pub struct ViewRaw;

impl ViewRaw {
    fn raw(message: &Value) -> String {
        let content = message
            .get("content")
            .and_then(Value::as_str)
            .unwrap_or_default();

        if content.is_empty() {
            return "This message has no text.".to_owned();
        }

        markdown::code_block("", content)
    }

    fn json(message: &Value) -> String {
        let pretty = serde_json::to_string_pretty(message).unwrap_or_default();

        markdown::code_block("json", &pretty)
    }
}

impl Plugin for ViewRaw {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn on_message_command(
        &mut self,
        _context: HookContext<'_>,
        invocation: &MessageInvocation<'_>,
    ) -> CommandReply {
        let Some(message) = invocation.message else {
            return CommandReply::text(UNAVAILABLE);
        };

        CommandReply::text(match invocation.command {
            VIEW_JSON => Self::json(message),
            _ => Self::raw(message),
        })
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use vibecord_plugin_api::{Session, Snowflake};

    use super::*;
    use crate::testing::context;

    fn invoke(command: &str, message: Option<&Value>) -> String {
        let session = Session::default();

        ViewRaw
            .on_message_command(
                context(&session),
                &MessageInvocation {
                    command,
                    message_id: Snowflake(1),
                    channel_id: Snowflake(2),
                    guild_id: None,
                    message,
                },
            )
            .content
    }

    #[test]
    fn shows_markdown_source_without_breaking_the_block() {
        let message = json!({ "id": "1", "content": "**hi** ```rust\nfn x() {}```" });

        assert_eq!(
            invoke(VIEW_RAW, Some(&message)),
            "```\n**hi** `\u{200b}``rust\nfn x() {}`\u{200b}``\n```"
        );
    }

    #[test]
    fn shows_json_and_explains_missing_messages() {
        let message = json!({ "id": "1" });

        assert_eq!(
            invoke(VIEW_JSON, Some(&message)),
            "```json\n{\n  \"id\": \"1\"\n}\n```"
        );
        assert_eq!(invoke(VIEW_RAW, None), UNAVAILABLE);
        assert_eq!(
            invoke(VIEW_RAW, Some(&json!({ "content": "" }))),
            "This message has no text."
        );
    }
}
