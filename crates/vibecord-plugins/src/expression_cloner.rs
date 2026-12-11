use base64::{Engine, engine::general_purpose::STANDARD};
use http::Method;
use serde_json::{Value, json};
use vibecord_plugin_api::{
    CommandReply, Fetch, Fetched, HookContext, Invocation, MessageCommand, MessageInvocation,
    Plugin, PluginMeta, Snowflake,
};
use vibecord_surface::{MediaHosts, Surface};

use crate::emoji::{Emoji, emojis};

const CLONE_EMOJIS: &str = "Clone Emojis";
const MAX_CLONES: usize = 5;
const MAX_EMOJI_BYTES: usize = 256 * 1024;
const IMAGE_TAG: &str = "image:";
const UPLOAD_TAG: &str = "upload:";
const UNAVAILABLE: &str =
    "Discord no longer has this message (it was deleted, or fetching it failed).";

static META: PluginMeta = PluginMeta {
    id: "expression-cloner",
    name: "Expression Cloner",
    description: "Adds Clone Emojis to the Apps menu, which copies a message's custom emojis into the server you use it in. Needs the permission to manage expressions there.",
    authors: &["vibecord"],
    enabled_by_default: false,
    message_commands: &[MessageCommand {
        name: CLONE_EMOJIS,
        description: "Copies the message's custom emojis into this server.",
    }],
    chat_commands: &[],
    settings: &[],
};

pub struct ExpressionCloner {
    media: MediaHosts,
}

fn index_of(tag: &str, prefix: &str) -> Option<usize> {
    tag.strip_prefix(prefix)?.parse().ok()
}

fn upload_failure(result: &Fetched) -> Option<String> {
    match &result.result {
        Ok(response) if response.is_success() => None,
        Ok(response) => Some(
            response
                .json()
                .and_then(|body| {
                    body.get("message")
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                })
                .unwrap_or_else(|| format!("HTTP {}", response.status)),
        ),
        Err(error) => Some(error.to_string()),
    }
}

impl ExpressionCloner {
    pub fn new(surface: &Surface) -> Self {
        Self {
            media: surface.media.clone(),
        }
    }

    fn uploads(
        &self,
        guild: Snowflake,
        found: &[Emoji],
        fetched: &[Fetched],
    ) -> (Vec<Fetch>, Vec<String>) {
        let mut uploads = Vec::new();
        let mut problems = Vec::new();

        for item in fetched {
            let Some(index) = index_of(&item.fetch.tag, IMAGE_TAG) else {
                continue;
            };
            let Some(emoji) = found.get(index) else {
                continue;
            };

            let image = item
                .response()
                .filter(|response| response.is_success())
                .map(|response| &response.body);

            match image {
                Some(bytes) if bytes.len() <= MAX_EMOJI_BYTES => {
                    let kind = if emoji.animated { "gif" } else { "png" };

                    uploads.push(
                        Fetch::discord(Method::POST, format!("/guilds/{guild}/emojis"))
                            .json(json!({
                                "name": emoji.name,
                                "image": format!("data:image/{kind};base64,{}", STANDARD.encode(bytes)),
                            }))
                            .tagged(format!("{UPLOAD_TAG}{index}")),
                    );
                }
                Some(_) => problems.push(format!(
                    "`:{}:` is larger than Discord's 256 KiB",
                    emoji.name
                )),
                None => problems.push(format!("`:{}:` could not be downloaded", emoji.name)),
            }
        }

        (uploads, problems)
    }
}

impl Plugin for ExpressionCloner {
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

        if invocation.guild_id.is_none() {
            return CommandReply::text(
                "Use Clone Emojis in a channel of the server to copy them into.",
            );
        }

        let found = emojis(message);

        if found.is_empty() {
            return CommandReply::text("This message has no custom emojis to clone.");
        }

        CommandReply::fetching(
            found
                .iter()
                .take(MAX_CLONES)
                .enumerate()
                .map(|(index, emoji)| {
                    Fetch::web(Method::GET, emoji.image_url(&self.media))
                        .tagged(format!("{IMAGE_TAG}{index}"))
                })
                .collect(),
        )
    }

    fn on_fetched(
        &mut self,
        _context: HookContext<'_>,
        invocation: Invocation<'_>,
        fetched: &[Fetched],
    ) -> CommandReply {
        let Invocation::Message(MessageInvocation {
            message: Some(message),
            guild_id: Some(guild),
            ..
        }) = invocation
        else {
            return CommandReply::text(UNAVAILABLE);
        };

        let found: Vec<Emoji> = emojis(message).into_iter().take(MAX_CLONES).collect();

        let uploaded: Vec<&Fetched> = fetched
            .iter()
            .filter(|item| index_of(&item.fetch.tag, UPLOAD_TAG).is_some())
            .collect();

        if uploaded.is_empty() {
            let (uploads, problems) = self.uploads(guild, &found, fetched);

            if uploads.is_empty() {
                return CommandReply::text(format!("Nothing was cloned: {}.", problems.join("; ")));
            }

            return CommandReply::fetching(uploads);
        }

        let lines: Vec<String> = uploaded
            .iter()
            .filter_map(|item| {
                let emoji = found.get(index_of(&item.fetch.tag, UPLOAD_TAG)?)?;

                Some(match upload_failure(item) {
                    None => format!("Cloned `:{}:`", emoji.name),
                    Some(reason) => format!("`:{}:` was refused: {reason}", emoji.name),
                })
            })
            .collect();

        CommandReply::text(lines.join("\n"))
    }
}

#[cfg(test)]
mod tests {
    use vibecord_plugin_api::{FetchResponse, FetchTarget, Session};

    use super::*;
    use crate::testing::context;

    fn message() -> Value {
        json!({ "content": "<:wave:11> <a:party:22>" })
    }

    fn invocation(message: &Value) -> MessageInvocation<'_> {
        MessageInvocation {
            command: CLONE_EMOJIS,
            message_id: Snowflake(1),
            channel_id: Snowflake(2),
            guild_id: Some(Snowflake(60)),
            message: Some(message),
        }
    }

    fn fetched(fetch: Fetch, status: u16, body: Vec<u8>) -> Fetched {
        Fetched {
            fetch,
            result: Ok(FetchResponse {
                status,
                content_type: None,
                body,
            }),
        }
    }

    #[test]
    fn images_are_downloaded_then_uploaded_to_the_server() {
        let session = Session::default();
        let message = message();
        let mut plugin = ExpressionCloner::new(&Surface::default());

        let downloads = plugin.on_message_command(context(&session), &invocation(&message));

        assert_eq!(
            downloads.fetches[1].target,
            FetchTarget::Web {
                url: "https://cdn.discordapp.com/emojis/22.gif".into()
            }
        );

        let uploads = plugin.on_fetched(
            context(&session),
            Invocation::Message(invocation(&message)),
            &[
                fetched(downloads.fetches[0].clone(), 200, b"png".to_vec()),
                fetched(downloads.fetches[1].clone(), 404, Vec::new()),
            ],
        );

        assert_eq!(uploads.fetches.len(), 1);
        assert_eq!(
            uploads.fetches[0].target,
            FetchTarget::Discord {
                route: "/guilds/60/emojis".into()
            }
        );
        assert_eq!(
            uploads.fetches[0].body,
            Some(json!({ "name": "wave", "image": "data:image/png;base64,cG5n" }))
        );

        let report = plugin.on_fetched(
            context(&session),
            Invocation::Message(invocation(&message)),
            &[fetched(
                uploads.fetches[0].clone(),
                400,
                br#"{"message":"Maximum number of emojis reached (50)"}"#.to_vec(),
            )],
        );

        assert_eq!(
            report.content,
            "`:wave:` was refused: Maximum number of emojis reached (50)"
        );
    }

    #[test]
    fn nothing_to_clone_says_why() {
        let session = Session::default();
        let plain = json!({ "content": "hi" });
        let mut plugin = ExpressionCloner::new(&Surface::default());

        assert_eq!(
            plugin
                .on_message_command(context(&session), &invocation(&plain))
                .content,
            "This message has no custom emojis to clone."
        );

        let message = message();
        let downloads = plugin.on_message_command(context(&session), &invocation(&message));

        let failed = plugin.on_fetched(
            context(&session),
            Invocation::Message(invocation(&message)),
            &[fetched(downloads.fetches[0].clone(), 500, Vec::new())],
        );

        assert_eq!(
            failed.content,
            "Nothing was cloned: `:wave:` could not be downloaded."
        );
    }
}
