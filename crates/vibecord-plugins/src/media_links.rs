use http::Method;
use serde_json::Value;
use vibecord_plugin_api::{
    CommandReply, Fetch, Fetched, HookContext, Invocation, MessageCommand, MessageInvocation,
    Plugin, PluginMeta,
};
use vibecord_surface::{MediaHosts, Surface};

use crate::markdown;

const MEDIA: &str = "Media";
const VOICE_MESSAGE_FLAG: u64 = 1 << 13;
const MAX_TEXT_FILE_BYTES: u64 = 64 * 1024;
const MAX_TEXT_FILES: usize = 3;
const MAX_SHOWN_CHARS: usize = 1200;
const FILE_TAG_PREFIX: &str = "file:";
const UNAVAILABLE: &str =
    "Discord no longer has this message (it was deleted, or fetching it failed).";
const TEXT_TYPES: &[&str] = &[
    "application/json",
    "application/xml",
    "application/javascript",
    "application/toml",
    "application/yaml",
    "application/x-yaml",
    "application/x-sh",
];
const TEXT_EXTENSIONS: &[&str] = &[
    "txt", "md", "log", "csv", "json", "toml", "yaml", "yml", "xml", "ini", "cfg", "conf", "rs",
    "py", "js", "ts", "java", "kt", "c", "h", "cpp", "hpp", "cs", "go", "rb", "lua", "sh", "sql",
    "html", "css",
];

static META: PluginMeta = PluginMeta {
    id: "media-links",
    name: "Media Links",
    description: "Adds Media to the Apps menu: direct links to a message's attachments, stickers and voice message, and the contents of small text files.",
    authors: &["vibecord"],
    enabled_by_default: true,
    required: false,
    settings: &[],
    message_commands: &[MessageCommand {
        name: MEDIA,
        description: "Lists the message's media links and shows small text files.",
        icon: None,
    }],
    chat_commands: &[],
};

pub struct MediaLinks {
    media: MediaHosts,
}

impl MediaLinks {
    pub fn new(surface: &Surface) -> Self {
        Self {
            media: surface.media.clone(),
        }
    }

    fn sticker_link(&self, sticker: &Value) -> Option<String> {
        let id = sticker.get("id").and_then(Value::as_str)?;
        let extension = match sticker.get("format_type").and_then(Value::as_u64) {
            Some(3) => "json",
            Some(4) => "gif",
            _ => "png",
        };

        Some(format!(
            "https://{}/stickers/{id}.{extension}",
            self.media.cdn
        ))
    }

    fn links(&self, message: &Value) -> Vec<String> {
        let mut lines = Vec::new();
        let voice = flags(message) & VOICE_MESSAGE_FLAG != 0;

        let attachments: Vec<String> = items(message, "attachments")
            .filter_map(|attachment| {
                let url = attachment.get("url").and_then(Value::as_str)?;
                let name = attachment
                    .get("filename")
                    .and_then(Value::as_str)
                    .unwrap_or("file");
                let mut line = format!("- [{}](<{url}>)", name.replace(['[', ']'], ""));

                if let Some(size) = attachment.get("size").and_then(Value::as_u64) {
                    line.push_str(&format!(" · {}", readable_size(size)));
                }

                if let Some(seconds) = attachment.get("duration_secs").and_then(Value::as_f64) {
                    line.push_str(&format!(" · {}", readable_duration(seconds)));
                }

                Some(line)
            })
            .collect();

        if !attachments.is_empty() {
            lines.push(
                if voice {
                    "**Voice message**"
                } else {
                    "**Attachments**"
                }
                .to_owned(),
            );
            lines.extend(attachments);
        }

        let stickers: Vec<String> = items(message, "sticker_items")
            .filter_map(|sticker| {
                let link = self.sticker_link(sticker)?;
                let name = sticker
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("sticker");

                Some(format!("- {name}: <{link}>"))
            })
            .collect();

        if !stickers.is_empty() {
            lines.push("**Stickers**".to_owned());
            lines.extend(stickers);
        }

        lines
    }
}

fn items<'a>(message: &'a Value, key: &str) -> impl Iterator<Item = &'a Value> {
    message
        .get(key)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
}

fn flags(message: &Value) -> u64 {
    message
        .get("flags")
        .and_then(Value::as_u64)
        .unwrap_or_default()
}

fn readable_size(bytes: u64) -> String {
    const KIB: f64 = 1024.0;

    let bytes_f = bytes as f64;

    match bytes {
        0..1024 => format!("{bytes} B"),
        1024..1_048_576 => format!("{:.1} KB", bytes_f / KIB),
        _ => format!("{:.1} MB", bytes_f / (KIB * KIB)),
    }
}

fn readable_duration(seconds: f64) -> String {
    let whole = seconds.round().max(0.0) as u64;

    format!("{}:{:02}", whole / 60, whole % 60)
}

fn extension(name: &str) -> Option<String> {
    name.rsplit_once('.')
        .map(|(_, extension)| extension.to_ascii_lowercase())
}

fn is_text(attachment: &Value) -> bool {
    let content_type = attachment
        .get("content_type")
        .and_then(Value::as_str)
        .map(|value| {
            value
                .split(';')
                .next()
                .unwrap_or_default()
                .trim()
                .to_ascii_lowercase()
        });
    let by_type = content_type
        .as_deref()
        .is_some_and(|kind| kind.starts_with("text/") || TEXT_TYPES.contains(&kind));
    let by_name = attachment
        .get("filename")
        .and_then(Value::as_str)
        .and_then(extension)
        .is_some_and(|extension| TEXT_EXTENSIONS.contains(&extension.as_str()));
    let small = attachment
        .get("size")
        .and_then(Value::as_u64)
        .is_some_and(|size| size <= MAX_TEXT_FILE_BYTES);

    (by_type || by_name) && small
}

fn text_files(message: &Value) -> Vec<(usize, &Value)> {
    items(message, "attachments")
        .enumerate()
        .filter(|(_, attachment)| is_text(attachment))
        .take(MAX_TEXT_FILES)
        .collect()
}

fn shown_contents(name: &str, text: &str) -> String {
    let language = extension(name)
        .filter(|extension| TEXT_EXTENSIONS.contains(&extension.as_str()) && extension != "txt")
        .unwrap_or_default();
    let shown: String = text.chars().take(MAX_SHOWN_CHARS).collect();
    let cut = shown.len() < text.len();

    let mut section = format!("**{name}**\n{}", markdown::code_block(&language, &shown));

    if cut {
        section.push('\n');
        section.push_str(&markdown::subtext(&format!(
            "First {MAX_SHOWN_CHARS} characters of {}",
            readable_size(text.len() as u64)
        )));
    }

    section
}

fn answer(links: Vec<String>, files: Vec<String>) -> CommandReply {
    let sections: Vec<String> = [links.join("\n")]
        .into_iter()
        .chain(files)
        .filter(|section| !section.is_empty())
        .collect();

    if sections.is_empty() {
        return CommandReply::text("This message has no attachments or stickers.");
    }

    CommandReply::text(sections.join("\n"))
}

impl Plugin for MediaLinks {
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

        let fetches: Vec<Fetch> = text_files(message)
            .into_iter()
            .filter_map(|(index, attachment)| {
                let url = attachment.get("url").and_then(Value::as_str)?;

                Some(Fetch::web(Method::GET, url).tagged(format!("{FILE_TAG_PREFIX}{index}")))
            })
            .collect();

        if fetches.is_empty() {
            return answer(self.links(message), Vec::new());
        }

        CommandReply::fetching(fetches)
    }

    fn on_fetched(
        &mut self,
        _context: HookContext<'_>,
        invocation: Invocation<'_>,
        fetched: &[Fetched],
    ) -> CommandReply {
        let Invocation::Message(MessageInvocation {
            message: Some(message),
            ..
        }) = invocation
        else {
            return CommandReply::text(UNAVAILABLE);
        };

        let files = text_files(message)
            .into_iter()
            .filter_map(|(index, attachment)| {
                let name = attachment
                    .get("filename")
                    .and_then(Value::as_str)
                    .unwrap_or("file");
                let result = Fetched::tagged(fetched, &format!("{FILE_TAG_PREFIX}{index}"))?;

                Some(match &result.result {
                    Ok(response) if response.is_success() => match response.text() {
                        Some(text) => shown_contents(name, text),
                        None => format!("**{name}** is not UTF-8 text."),
                    },
                    Ok(response) => format!(
                        "**{name}** could not be fetched (HTTP {}).",
                        response.status
                    ),
                    Err(error) => format!("**{name}** could not be fetched: {error}."),
                })
            })
            .collect();

        answer(self.links(message), files)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use vibecord_plugin_api::{FetchResponse, FetchTarget, Session, Snowflake};

    use super::*;
    use crate::testing::context;

    fn plugin() -> MediaLinks {
        MediaLinks::new(&Surface::default())
    }

    fn invocation(message: Option<&Value>) -> MessageInvocation<'_> {
        MessageInvocation {
            command: MEDIA,
            message_id: Snowflake(1),
            channel_id: Snowflake(2),
            guild_id: None,
            message,
        }
    }

    fn message() -> Value {
        json!({
            "content": "look",
            "attachments": [
                { "filename": "cat.png", "url": "https://cdn.discordapp.com/attachments/2/10/cat.png?ex=1", "size": 2048, "content_type": "image/png" },
                { "filename": "notes.rs", "url": "https://cdn.discordapp.com/attachments/2/11/notes.rs?ex=2", "size": 40, "content_type": "text/x-rust; charset=utf-8" },
                { "filename": "big.log", "url": "https://cdn.discordapp.com/attachments/2/12/big.log", "size": 900_000 },
            ],
            "sticker_items": [{ "id": "77", "name": "wave", "format_type": 4 }],
        })
    }

    #[test]
    fn links_cover_attachments_and_stickers() {
        let session = Session::default();
        let message = json!({
            "attachments": [{ "filename": "cat.png", "url": "https://cdn.example/cat.png", "size": 2048 }],
            "sticker_items": [{ "id": "77", "name": "wave", "format_type": 1 }],
        });

        let reply = plugin().on_message_command(context(&session), &invocation(Some(&message)));

        assert_eq!(
            reply.content,
            "**Attachments**\n- [cat.png](<https://cdn.example/cat.png>) · 2.0 KB\n**Stickers**\n- wave: <https://cdn.discordapp.com/stickers/77.png>"
        );
    }

    #[test]
    fn voice_messages_are_named_with_their_length() {
        let session = Session::default();
        let message = json!({
            "flags": VOICE_MESSAGE_FLAG,
            "attachments": [{ "filename": "voice-message.ogg", "url": "https://cdn.example/v.ogg", "size": 9000, "duration_secs": 7.4 }],
        });

        let reply = plugin().on_message_command(context(&session), &invocation(Some(&message)));

        assert_eq!(
            reply.content,
            "**Voice message**\n- [voice-message.ogg](<https://cdn.example/v.ogg>) · 8.8 KB · 0:07"
        );
    }

    #[test]
    fn small_text_files_are_fetched_and_shown() {
        let session = Session::default();
        let message = message();
        let mut plugin = plugin();

        let reply = plugin.on_message_command(context(&session), &invocation(Some(&message)));

        assert_eq!(reply.fetches.len(), 1);
        assert_eq!(
            reply.fetches[0].target,
            FetchTarget::Web {
                url: "https://cdn.discordapp.com/attachments/2/11/notes.rs?ex=2".into()
            }
        );

        let fetched = Fetched {
            fetch: reply.fetches[0].clone(),
            result: Ok(FetchResponse {
                status: 200,
                content_type: Some("text/x-rust".into()),
                body: b"fn main() {}\n```".to_vec(),
            }),
        };
        let done = plugin.on_fetched(
            context(&session),
            Invocation::Message(invocation(Some(&message))),
            &[fetched],
        );

        assert!(done.content.starts_with("**Attachments**\n- [cat.png]"));
        assert!(
            done.content
                .contains("**Stickers**\n- wave: <https://cdn.discordapp.com/stickers/77.gif>")
        );
        assert!(
            done.content
                .ends_with("**notes.rs**\n```rs\nfn main() {}\n`\u{200b}``\n```")
        );
    }

    #[test]
    fn long_files_are_cut_and_failures_explained() {
        assert!(
            shown_contents("a.txt", &"x".repeat(5000))
                .ends_with("-# First 1200 characters of 4.9 KB")
        );

        let session = Session::default();
        let message = message();
        let fetch = Fetch::web(Method::GET, "https://cdn.example/notes.rs").tagged("file:1");

        let done = plugin().on_fetched(
            context(&session),
            Invocation::Message(invocation(Some(&message))),
            &[Fetched {
                fetch,
                result: Ok(FetchResponse {
                    status: 404,
                    content_type: None,
                    body: Vec::new(),
                }),
            }],
        );

        assert!(
            done.content
                .ends_with("**notes.rs** could not be fetched (HTTP 404).")
        );
        assert_eq!(
            plugin()
                .on_message_command(context(&session), &invocation(Some(&json!({}))))
                .content,
            "This message has no attachments or stickers."
        );
        assert_eq!(
            plugin()
                .on_message_command(context(&session), &invocation(None))
                .content,
            UNAVAILABLE
        );
    }
}
