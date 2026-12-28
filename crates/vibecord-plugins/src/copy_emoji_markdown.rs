use serde_json::Value;
use unicode_segmentation::UnicodeSegmentation;
use vibecord_plugin_api::{
    CommandReply, HookContext, MessageCommand, MessageInvocation, Plugin, PluginMeta,
    PluginSettings, SettingSpec,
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
    settings: &[SettingSpec::bool(
        "copy_unicode",
        "List standard emojis too.",
        false,
    )],
};

const TEXT_SYMBOLS: &[&str] = &["\u{a9}", "\u{ae}", "\u{2122}"];

fn unicode_emojis(message: &Value) -> Vec<String> {
    let content = message
        .get("content")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let reacted = message
        .get("reactions")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|reaction| reaction.get("emoji"))
        .filter(|emoji| emoji.get("id").is_none_or(Value::is_null))
        .filter_map(|emoji| emoji.get("name").and_then(Value::as_str));
    let mut found: Vec<String> = Vec::new();

    for grapheme in content.graphemes(true).chain(reacted) {
        if emojis::get(grapheme).is_some()
            && !TEXT_SYMBOLS.contains(&grapheme)
            && !found.iter().any(|known| known == grapheme)
        {
            found.push(grapheme.to_owned());
        }
    }

    found
}

pub struct CopyEmojiMarkdown {
    media: MediaHosts,
    unicode: bool,
}

impl CopyEmojiMarkdown {
    pub fn new(surface: &Surface) -> Self {
        Self {
            media: surface.media.clone(),
            unicode: false,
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

    fn configure(&mut self, settings: &PluginSettings) {
        self.unicode = settings.bool("copy_unicode");
    }

    fn on_message_command(
        &mut self,
        _context: HookContext<'_>,
        invocation: &MessageInvocation<'_>,
    ) -> CommandReply {
        let Some(message) = invocation.message else {
            return CommandReply::text(UNAVAILABLE);
        };

        let custom = emojis(message);
        let mut lines: Vec<String> = custom.iter().map(|emoji| self.line(emoji)).collect();

        if self.unicode {
            lines.extend(
                unicode_emojis(message)
                    .into_iter()
                    .map(|emoji| format!("`{emoji}`")),
            );
        }

        if lines.is_empty() {
            return CommandReply::text("This message has no custom emojis.");
        }

        if lines.len() > MAX_EMOJIS {
            let more = lines.len() - MAX_EMOJIS;

            lines.truncate(MAX_EMOJIS);
            lines.push(format!("-# and {more} more"));
        }

        CommandReply::text(lines.join("\n"))
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};
    use vibecord_plugin_api::{Session, Snowflake};

    use super::*;
    use crate::testing::{configured, context};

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

    #[test]
    fn standard_emojis_are_listed_only_when_asked() {
        let session = Session::default();
        let message = json!({
            "content": "1 \u{a9} \u{1f44d}\u{1f3fd} <:wave:11> \u{1f44d}\u{1f3fd}",
            "reactions": [{ "emoji": { "name": "\u{1f602}", "id": null } }],
        });
        let invocation = MessageInvocation {
            command: EMOJI_MARKDOWN,
            message_id: Snowflake(1),
            channel_id: Snowflake(2),
            guild_id: None,
            message: Some(&message),
        };
        let mut asking = configured(
            CopyEmojiMarkdown::new(&Surface::default()),
            json!({ "copy_unicode": true }),
        );

        let listed = asking
            .on_message_command(context(&session), &invocation)
            .content;

        assert_eq!(
            listed.lines().skip(1).collect::<Vec<_>>(),
            ["`\u{1f44d}\u{1f3fd}`", "`\u{1f602}`"]
        );
        assert_eq!(invoke(Some(&message)).lines().count(), 1);
    }
}
