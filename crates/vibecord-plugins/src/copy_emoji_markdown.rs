use vibecord_plugin_api::{
    CommandReply, HookContext, MessageCommand, MessageInvocation, Plugin, PluginMeta,
};
use vibecord_surface::{MediaHosts, Surface};

use crate::emoji::{Emoji, emojis};

const EMOJI_MARKDOWN: &str = "Emoji Markdown";
const MAX_EMOJIS: usize = 25;
const UNAVAILABLE: &str =
    "Discord no longer has this message (it was deleted, or fetching it failed).";

static META: PluginMeta = PluginMeta {
    id: "copy-emoji-markdown",
    name: "Copy Emoji Markdown",
    description: "Adds Emoji Markdown to the Apps menu: the markdown and image link of every custom emoji in a message and its reactions.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[MessageCommand {
        name: EMOJI_MARKDOWN,
        description: "Lists the message's custom emojis as markdown.",
        icon: None,
    }],
    chat_commands: &[],
    settings: &[],
};

pub struct CopyEmojiMarkdown {
    media: MediaHosts,
}

impl CopyEmojiMarkdown {
    pub fn new(surface: &Surface) -> Self {
        Self {
            media: surface.media.clone(),
        }
    }

    fn line(&self, emoji: &Emoji) -> String {
        format!(
            "`{}` [image](<{}>)",
            emoji.markdown(),
            emoji.image_url(&self.media)
        )
    }
}

impl Plugin for CopyEmojiMarkdown {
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

        let found = emojis(message);

        if found.is_empty() {
            return CommandReply::text("This message has no custom emojis.");
        }

        let mut lines: Vec<String> = found
            .iter()
            .take(MAX_EMOJIS)
            .map(|emoji| self.line(emoji))
            .collect();

        if found.len() > MAX_EMOJIS {
            lines.push(format!("-# and {} more", found.len() - MAX_EMOJIS));
        }

        CommandReply::text(lines.join("\n"))
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};
    use vibecord_plugin_api::{Session, Snowflake};

    use super::*;
    use crate::testing::context;

    fn invoke(message: Option<&Value>) -> String {
        let session = Session::default();

        CopyEmojiMarkdown::new(&Surface::default())
            .on_message_command(
                context(&session),
                &MessageInvocation {
                    command: EMOJI_MARKDOWN,
                    message_id: Snowflake(1),
                    channel_id: Snowflake(2),
                    guild_id: None,
                    message,
                },
            )
            .content
    }

    #[test]
    fn written_and_reacted_emojis_are_listed_once() {
        let message = json!({
            "content": "hi <:wave:11> <a:party_blob:22> <@33> <:wave:11> <t:5:R>",
            "reactions": [
                { "emoji": { "name": "pog", "id": "44", "animated": false } },
                { "emoji": { "name": "👍", "id": null } },
                { "emoji": { "name": "party_blob", "id": "22", "animated": true } },
            ],
        });

        assert_eq!(
            invoke(Some(&message)),
            "`<:wave:11>` [image](<https://cdn.discordapp.com/emojis/11.png>)\n`<a:party_blob:22>` [image](<https://cdn.discordapp.com/emojis/22.gif>)\n`<:pog:44>` [image](<https://cdn.discordapp.com/emojis/44.png>)"
        );
    }

    #[test]
    fn messages_without_custom_emojis_say_so() {
        assert_eq!(
            invoke(Some(&json!({ "content": "plain :) <@1>" }))),
            "This message has no custom emojis."
        );
        assert_eq!(invoke(None), UNAVAILABLE);
    }
}
