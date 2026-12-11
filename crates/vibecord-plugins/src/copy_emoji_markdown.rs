use serde_json::Value;
use vibecord_plugin_api::{
    CommandReply, HookContext, MessageCommand, MessageInvocation, Plugin, PluginMeta,
};
use vibecord_surface::{MediaHosts, Surface};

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
    message_commands: &[MessageCommand {
        name: EMOJI_MARKDOWN,
        description: "Lists the message's custom emojis as markdown.",
    }],
    chat_commands: &[],
    settings: &[],
};

#[derive(Clone, Debug, PartialEq, Eq)]
struct Emoji {
    name: String,
    id: String,
    animated: bool,
}

impl Emoji {
    fn markdown(&self) -> String {
        let prefix = if self.animated { "a" } else { "" };

        format!("<{prefix}:{}:{}>", self.name, self.id)
    }
}

fn parse_tag(tag: &str) -> Option<Emoji> {
    let (animated, rest) = match tag.strip_prefix("a:") {
        Some(rest) => (true, rest),
        None => (false, tag.strip_prefix(':')?),
    };
    let (name, id) = rest.split_once(':')?;

    let valid_name = !name.is_empty()
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_');
    let valid_id = !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_digit());

    (valid_name && valid_id).then(|| Emoji {
        name: name.to_owned(),
        id: id.to_owned(),
        animated,
    })
}

fn emojis(message: &Value) -> Vec<Emoji> {
    let content = message
        .get("content")
        .and_then(Value::as_str)
        .unwrap_or_default();

    let written = content
        .split('<')
        .skip(1)
        .filter_map(|piece| piece.split_once('>'))
        .filter_map(|(tag, _)| parse_tag(tag));

    let reacted = message
        .get("reactions")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|reaction| {
            let emoji = reaction.get("emoji")?;

            Some(Emoji {
                name: emoji.get("name")?.as_str()?.to_owned(),
                id: emoji.get("id")?.as_str()?.to_owned(),
                animated: emoji.get("animated").and_then(Value::as_bool) == Some(true),
            })
        });

    let mut found: Vec<Emoji> = Vec::new();

    for emoji in written.chain(reacted) {
        if !found.iter().any(|known| known.id == emoji.id) {
            found.push(emoji);
        }
    }

    found
}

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
        let extension = if emoji.animated { "gif" } else { "png" };

        format!(
            "`{}` [image](<https://{}/emojis/{}.{extension}>)",
            emoji.markdown(),
            self.media.cdn,
            emoji.id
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
    use serde_json::json;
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
