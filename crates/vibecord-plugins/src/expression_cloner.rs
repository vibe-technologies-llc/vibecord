use base64::{Engine, engine::general_purpose::STANDARD};
use http::Method;
use serde_json::{Value, json};
use vibecord_plugin_api::{
    CommandReply, Fetch, Fetched, HookContext, Invocation, MessageCommand, MessageInvocation,
    Plugin, PluginMeta, Snowflake,
};
use vibecord_surface::{MediaHosts, Surface};

use crate::{
    emoji::{Emoji, emojis},
    multipart::Form,
};

const CLONE_EXPRESSIONS: &str = "Clone Expressions";
const MAX_CLONES: usize = 5;
const MAX_EMOJI_BYTES: usize = 256 * 1024;
const MAX_STICKER_BYTES: usize = 512 * 1024;
const IMAGE_TAG: &str = "image:";
const UPLOAD_TAG: &str = "upload:";
const STICKER_IMAGE_TAG: &str = "sticker-image";
const STICKER_INFO_TAG: &str = "sticker-info";
const STICKER_UPLOAD_TAG: &str = "sticker-upload";
const LOTTIE: u64 = 3;
const GIF_STICKER: u64 = 4;
const FALLBACK_TAGS: &str = "star";
const UNAVAILABLE: &str =
    "Discord no longer has this message (it was deleted, or fetching it failed).";

static META: PluginMeta = PluginMeta {
    id: "expression-cloner",
    name: "Expression Cloner",
    description: "Adds Clone Expressions to the Apps menu, which copies a message's custom emojis and its sticker into the server you use it in. Needs the permission to manage expressions there.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[MessageCommand {
        name: CLONE_EXPRESSIONS,
        description: "Copies the message's custom emojis and sticker into this server.",
        icon: None,
    }],
    chat_commands: &[],
    settings: &[],
};

pub struct ExpressionCloner {
    media: MediaHosts,
}

struct Sticker {
    id: Snowflake,
    name: String,
    format: u64,
}

impl Sticker {
    fn of(message: &Value) -> Option<Self> {
        let item = message
            .get("sticker_items")
            .or_else(|| message.get("stickers"))?
            .as_array()?
            .first()?;

        Some(Self {
            id: Snowflake::field(item, "id")?,
            name: item.get("name")?.as_str()?.to_owned(),
            format: item.get("format_type").and_then(Value::as_u64).unwrap_or(1),
        })
    }

    fn extension(&self) -> &'static str {
        if self.format == GIF_STICKER {
            "gif"
        } else {
            "png"
        }
    }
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

    fn sticker_fetches(&self, sticker: &Sticker) -> Vec<Fetch> {
        vec![
            Fetch::web(
                Method::GET,
                format!(
                    "https://{}/stickers/{}.{}",
                    self.media.cdn,
                    sticker.id,
                    sticker.extension()
                ),
            )
            .tagged(STICKER_IMAGE_TAG),
            Fetch::discord(Method::GET, format!("/stickers/{}", sticker.id))
                .tagged(STICKER_INFO_TAG),
        ]
    }

    fn sticker_upload(
        &self,
        guild: Snowflake,
        sticker: &Sticker,
        fetched: &[Fetched],
    ) -> Result<Option<Fetch>, String> {
        let Some(item) = Fetched::tagged(fetched, STICKER_IMAGE_TAG) else {
            return Ok(None);
        };
        let Some(image) = item
            .response()
            .filter(|response| response.is_success())
            .map(|response| &response.body)
        else {
            return Err(format!(
                "the sticker `{}` could not be downloaded",
                sticker.name
            ));
        };

        if image.len() > MAX_STICKER_BYTES {
            return Err(format!(
                "the sticker `{}` is larger than Discord's 512 KiB",
                sticker.name
            ));
        }

        let info = Fetched::tagged(fetched, STICKER_INFO_TAG)
            .and_then(Fetched::response)
            .filter(|response| response.is_success())
            .and_then(|response| response.json())
            .unwrap_or_default();
        let text = |key: &str| {
            info.get(key)
                .and_then(Value::as_str)
                .filter(|value| !value.is_empty())
                .map(str::to_owned)
        };
        let extension = sticker.extension();
        let (content_type, body) = Form::new()
            .text("name", &sticker.name)
            .text(
                "tags",
                &text("tags").unwrap_or_else(|| FALLBACK_TAGS.to_owned()),
            )
            .text("description", &text("description").unwrap_or_default())
            .file(
                "file",
                &format!("sticker.{extension}"),
                &format!("image/{extension}"),
                image,
            )
            .finish();

        Ok(Some(
            Fetch::discord(Method::POST, format!("/guilds/{guild}/stickers"))
                .bytes(content_type, body)
                .tagged(STICKER_UPLOAD_TAG),
        ))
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
                "Use Clone Expressions in a channel of the server to copy them into.",
            );
        }

        let found = emojis(message);
        let sticker = Sticker::of(message);

        if let Some(sticker) = &sticker
            && sticker.format == LOTTIE
            && found.is_empty()
        {
            return CommandReply::text(format!(
                "The sticker `{}` is animated with Lottie, which only Discord may upload.",
                sticker.name
            ));
        }

        let mut fetches: Vec<Fetch> = found
            .iter()
            .take(MAX_CLONES)
            .enumerate()
            .map(|(index, emoji)| {
                Fetch::web(Method::GET, emoji.image_url(&self.media))
                    .tagged(format!("{IMAGE_TAG}{index}"))
            })
            .collect();

        if let Some(sticker) = sticker.filter(|sticker| sticker.format != LOTTIE) {
            fetches.extend(self.sticker_fetches(&sticker));
        }

        if fetches.is_empty() {
            return CommandReply::text("This message has no custom emojis or sticker to clone.");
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
            guild_id: Some(guild),
            ..
        }) = invocation
        else {
            return CommandReply::text(UNAVAILABLE);
        };

        let found: Vec<Emoji> = emojis(message).into_iter().take(MAX_CLONES).collect();

        let sticker = Sticker::of(message);
        let uploaded: Vec<&Fetched> = fetched
            .iter()
            .filter(|item| index_of(&item.fetch.tag, UPLOAD_TAG).is_some())
            .collect();
        let sticker_uploaded = Fetched::tagged(fetched, STICKER_UPLOAD_TAG);

        if uploaded.is_empty() && sticker_uploaded.is_none() {
            let (mut uploads, mut problems) = self.uploads(guild, &found, fetched);

            match sticker
                .as_ref()
                .map(|sticker| self.sticker_upload(guild, sticker, fetched))
            {
                Some(Ok(Some(upload))) => uploads.push(upload),
                Some(Err(problem)) => problems.push(problem),
                Some(Ok(None)) | None => {}
            }

            if uploads.is_empty() {
                return CommandReply::text(format!("Nothing was cloned: {}.", problems.join("; ")));
            }

            return CommandReply::fetching(uploads);
        }

        let mut lines: Vec<String> = uploaded
            .iter()
            .filter_map(|item| {
                let emoji = found.get(index_of(&item.fetch.tag, UPLOAD_TAG)?)?;

                Some(match upload_failure(item) {
                    None => format!("Cloned `:{}:`", emoji.name),
                    Some(reason) => format!("`:{}:` was refused: {reason}", emoji.name),
                })
            })
            .collect();

        if let (Some(item), Some(sticker)) = (sticker_uploaded, &sticker) {
            lines.push(match upload_failure(item) {
                None => format!("Cloned the sticker `{}`", sticker.name),
                Some(reason) => format!("The sticker `{}` was refused: {reason}", sticker.name),
            });
        }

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
            command: CLONE_EXPRESSIONS,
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
    fn a_sticker_is_uploaded_as_a_form() {
        let session = Session::default();
        let message = json!({ "content": "", "sticker_items": [{ "id": "33", "name": "Hello", "format_type": 4 }] });
        let mut plugin = ExpressionCloner::new(&Surface::default());

        let downloads = plugin.on_message_command(context(&session), &invocation(&message));

        assert_eq!(
            downloads.fetches[0].target,
            FetchTarget::Web {
                url: "https://cdn.discordapp.com/stickers/33.gif".into()
            }
        );

        let uploads = plugin.on_fetched(
            context(&session),
            Invocation::Message(invocation(&message)),
            &[
                fetched(downloads.fetches[0].clone(), 200, b"GIF89a".to_vec()),
                fetched(
                    downloads.fetches[1].clone(),
                    200,
                    br#"{"tags":"wave","description":"hi there"}"#.to_vec(),
                ),
            ],
        );
        let upload = &uploads.fetches[0];
        let form = String::from_utf8(upload.raw.as_ref().unwrap().data.clone()).unwrap();

        assert_eq!(
            upload.target,
            FetchTarget::Discord {
                route: "/guilds/60/stickers".into()
            }
        );
        assert!(form.contains("name=\"name\"\r\n\r\nHello\r\n"));
        assert!(form.contains("name=\"tags\"\r\n\r\nwave\r\n"));
        assert!(form.contains("name=\"description\"\r\n\r\nhi there\r\n"));
        assert!(
            form.contains("filename=\"sticker.gif\"\r\nContent-Type: image/gif\r\n\r\nGIF89a\r\n")
        );

        let report = plugin.on_fetched(
            context(&session),
            Invocation::Message(invocation(&message)),
            &[fetched(upload.clone(), 200, b"{}".to_vec())],
        );

        assert_eq!(report.content, "Cloned the sticker `Hello`");

        let lottie =
            json!({ "sticker_items": [{ "id": "34", "name": "Dance", "format_type": 3 }] });

        assert!(
            plugin
                .on_message_command(context(&session), &invocation(&lottie))
                .content
                .contains("Lottie")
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
            "This message has no custom emojis or sticker to clone."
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
