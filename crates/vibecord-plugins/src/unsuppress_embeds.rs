use http::Method;
use serde_json::{Value, json};
use vibecord_plugin_api::{
    CommandReply, Fetch, Fetched, HookContext, Invocation, MessageCommand, MessageInvocation,
    Plugin, PluginMeta,
};

const UNSUPPRESS_EMBEDS: &str = "Unsuppress Embeds";
const SUPPRESS_EMBEDS: u64 = 1 << 2;
const PATCH_TAG: &str = "flags";
const UNAVAILABLE: &str =
    "Discord no longer has this message (it was deleted, or fetching it failed).";

static META: PluginMeta = PluginMeta {
    id: "unsuppress-embeds",
    name: "Unsuppress Embeds",
    description: "Adds Unsuppress Embeds to the Apps menu, which brings back the link previews someone removed from a message. Works on your own messages, or anywhere you can manage messages.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[MessageCommand {
        name: UNSUPPRESS_EMBEDS,
        description: "Shows the message's link previews again.",
        icon: None,
    }],
    chat_commands: &[],
    settings: &[],
};

pub struct UnsuppressEmbeds;

impl Plugin for UnsuppressEmbeds {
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

        let flags = message.get("flags").and_then(Value::as_u64).unwrap_or(0);

        if flags & SUPPRESS_EMBEDS == 0 {
            return CommandReply::text("This message's embeds are not suppressed.");
        }

        CommandReply::fetching(vec![
            Fetch::discord(
                Method::PATCH,
                format!(
                    "/channels/{}/messages/{}",
                    invocation.channel_id, invocation.message_id
                ),
            )
            .json(json!({ "flags": flags & !SUPPRESS_EMBEDS }))
            .tagged(PATCH_TAG),
        ])
    }

    fn on_fetched(
        &mut self,
        _context: HookContext<'_>,
        _invocation: Invocation<'_>,
        fetched: &[Fetched],
    ) -> CommandReply {
        let Some(result) = Fetched::tagged(fetched, PATCH_TAG).map(|fetched| &fetched.result)
        else {
            return CommandReply::text("The change was never sent.");
        };

        match result {
            Ok(response) if response.is_success() => CommandReply::quiet(),
            Ok(response) if response.status == 403 => CommandReply::text(
                "Discord refused: only the author or someone who can manage messages may do this.",
            ),

            Ok(response) => {
                CommandReply::text(format!("Discord refused (HTTP {}).", response.status))
            }

            Err(error) => CommandReply::text(format!("Asking Discord failed: {error}.")),
        }
    }
}

#[cfg(test)]
mod tests {
    use vibecord_plugin_api::{FetchTarget, Session, Snowflake};

    use super::*;
    use crate::testing::context;

    fn invoke(message: Option<&Value>) -> CommandReply {
        let session = Session::default();

        UnsuppressEmbeds.on_message_command(
            context(&session),
            &MessageInvocation {
                command: UNSUPPRESS_EMBEDS,
                message_id: Snowflake(9),
                channel_id: Snowflake(50),
                guild_id: None,
                message,
            },
        )
    }

    #[test]
    fn suppressed_embeds_are_patched_back_keeping_other_flags() {
        let reply = invoke(Some(&json!({ "flags": 4 | 4096 })));

        assert_eq!(reply.fetches[0].method, Method::PATCH);
        assert_eq!(
            reply.fetches[0].target,
            FetchTarget::Discord {
                route: "/channels/50/messages/9".into()
            }
        );
        assert_eq!(reply.fetches[0].body, Some(json!({ "flags": 4096 })));
    }

    #[test]
    fn nothing_to_do_says_so() {
        assert_eq!(
            invoke(Some(&json!({ "flags": 0 }))).content,
            "This message's embeds are not suppressed."
        );
        assert_eq!(invoke(None).content, UNAVAILABLE);
    }
}
