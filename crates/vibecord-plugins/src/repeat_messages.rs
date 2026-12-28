use http::Method;
use serde_json::{Value, json};
use vibecord_plugin_api::{
    CommandReply, Fetch, Fetched, HookContext, Invocation, MessageCommand, MessageInvocation,
    Plugin, PluginMeta, PluginSettings, SettingSpec,
};

use crate::target;

const REPEAT: &str = "Repeat Message";
const SEND_TAG: &str = "send";
const MAX_CONTENT_CHARS: usize = 2000;

static META: PluginMeta = PluginMeta {
    id: "repeat-messages",
    name: "Repeat Messages",
    description: "Adds Repeat Message to the Apps menu, which posts the message's text and attachment links again as you, without pinging anyone.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[MessageCommand {
        name: REPEAT,
        description: "Posts the message again as you.",
        icon: None,
    }],
    chat_commands: &[],
    settings: &[SettingSpec::bool(
        "as_reply",
        "Send the repeat as a reply to the message.",
        false,
    )],
};

#[derive(Default)]
pub struct RepeatMessages {
    as_reply: bool,
}

fn repeated(message: &Value) -> String {
    let content = message.get("content").and_then(Value::as_str);
    let links = message
        .get("attachments")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|attachment| attachment.get("url").and_then(Value::as_str));

    content
        .into_iter()
        .filter(|text| !text.is_empty())
        .chain(links)
        .collect::<Vec<_>>()
        .join("\n")
}

impl Plugin for RepeatMessages {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn configure(&mut self, settings: &PluginSettings) {
        self.as_reply = settings.bool("as_reply");
    }

    fn on_message_command(
        &mut self,
        _context: HookContext<'_>,
        invocation: &MessageInvocation<'_>,
    ) -> CommandReply {
        let Some(message) = invocation.message else {
            return CommandReply::text(target::UNAVAILABLE);
        };
        let content = repeated(message);

        if content.is_empty() {
            return CommandReply::text("This message has no text or files to repeat.");
        }

        if content.chars().count() > MAX_CONTENT_CHARS {
            return CommandReply::text("This message is too long to send again in one message.");
        }

        let mut body = json!({
            "content": content,
            "allowed_mentions": { "parse": [] },
        });

        if self.as_reply {
            body["message_reference"] = json!({
                "message_id": invocation.message_id.json(),
                "channel_id": invocation.channel_id.json(),
            });
        }

        CommandReply::fetching_quietly(vec![
            Fetch::discord(
                Method::POST,
                format!("/channels/{}/messages", invocation.channel_id),
            )
            .json(body)
            .tagged(SEND_TAG),
        ])
    }

    fn on_fetched(
        &mut self,
        _context: HookContext<'_>,
        _invocation: Invocation<'_>,
        fetched: &[Fetched],
    ) -> CommandReply {
        match Fetched::tagged(fetched, SEND_TAG).map(|sent| &sent.result) {
            Some(Ok(response)) if response.is_success() => CommandReply::quiet(),
            Some(Ok(response)) => CommandReply::text(format!(
                "Discord refused the repeat (HTTP {}).",
                response.status
            )),
            Some(Err(error)) => CommandReply::text(format!("Repeating failed: {error}.")),
            None => CommandReply::text("The message was never sent."),
        }
    }
}

#[cfg(test)]
mod tests {
    use vibecord_plugin_api::{FetchTarget, Session, Snowflake};

    use super::*;
    use crate::testing::{configured, context, fetched};

    fn invocation(message: &Value) -> MessageInvocation<'_> {
        MessageInvocation {
            command: REPEAT,
            message_id: Snowflake(9),
            channel_id: Snowflake(50),
            guild_id: None,
            message: Some(message),
        }
    }

    fn repeat(settings: Value, message: &Value) -> CommandReply {
        let session = Session::default();

        configured(RepeatMessages::default(), settings)
            .on_message_command(context(&session), &invocation(message))
    }

    #[test]
    fn content_and_attachment_links_are_posted_without_pings() {
        let message = json!({
            "content": "hi @everyone",
            "attachments": [{ "url": "https://cdn.example/a.png" }],
        });

        let reply = repeat(json!({}), &message);

        assert!(reply.quiet);
        assert_eq!(
            reply.fetches[0].target,
            FetchTarget::Discord {
                route: "/channels/50/messages".into()
            }
        );
        assert_eq!(
            reply.fetches[0].body,
            Some(json!({
                "content": "hi @everyone\nhttps://cdn.example/a.png",
                "allowed_mentions": { "parse": [] },
            }))
        );
    }

    #[test]
    fn as_reply_references_the_message() {
        let reply = repeat(json!({ "as_reply": true }), &json!({ "content": "x" }));

        assert_eq!(
            reply.fetches[0].body.as_ref().unwrap()["message_reference"],
            json!({ "message_id": "9", "channel_id": "50" })
        );
    }

    #[test]
    fn empty_and_missing_messages_send_nothing() {
        let session = Session::default();
        let empty = repeat(json!({}), &json!({ "content": "", "attachments": [{}] }));
        let long = repeat(json!({}), &json!({ "content": "x".repeat(2001) }));
        let missing = RepeatMessages::default().on_message_command(
            context(&session),
            &MessageInvocation {
                message: None,
                ..invocation(&Value::Null)
            },
        );

        assert!(empty.fetches.is_empty() && long.fetches.is_empty());
        assert_eq!(missing.content, target::UNAVAILABLE);
    }

    #[test]
    fn a_send_is_quiet_and_a_refusal_is_told() {
        let session = Session::default();
        let message = json!({ "content": "x" });
        let fetch = repeat(json!({}), &message).fetches.remove(0);
        let mut plugin = RepeatMessages::default();

        let sent = plugin.on_fetched(
            context(&session),
            Invocation::Message(invocation(&message)),
            &[fetched(fetch.clone(), 200)],
        );
        let refused = plugin.on_fetched(
            context(&session),
            Invocation::Message(invocation(&message)),
            &[fetched(fetch, 403)],
        );

        assert_eq!(sent, CommandReply::quiet());
        assert_eq!(refused.content, "Discord refused the repeat (HTTP 403).");
    }
}
