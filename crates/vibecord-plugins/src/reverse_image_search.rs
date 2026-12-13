use serde_json::Value;
use vibecord_plugin_api::{
    CommandReply, HookContext, MessageCommand, MessageInvocation, Plugin, PluginMeta,
    PluginSettings, SettingKind, SettingSpec,
};

use crate::encoding::percent_encode;

const REVERSE_IMAGE_SEARCH: &str = "Reverse Image Search";
const CONTENT_BUDGET: usize = 3800;
const IMAGE_EXTENSIONS: &[&str] = &["png", "jpg", "jpeg", "gif", "webp", "avif", "bmp"];
const UNAVAILABLE: &str =
    "Discord no longer has this message (it was deleted, or fetching it failed).";

struct Engine {
    key: &'static str,
    name: &'static str,
    search_prefix: &'static str,
}

const ENGINES: &[Engine] = &[
    Engine {
        key: "google_lens",
        name: "Google Lens",
        search_prefix: "https://lens.google.com/uploadbyurl?url=",
    },
    Engine {
        key: "yandex",
        name: "Yandex",
        search_prefix: "https://yandex.com/images/search?rpt=imageview&url=",
    },
    Engine {
        key: "saucenao",
        name: "SauceNAO",
        search_prefix: "https://saucenao.com/search.php?url=",
    },
    Engine {
        key: "tineye",
        name: "TinEye",
        search_prefix: "https://tineye.com/search?url=",
    },
    Engine {
        key: "bing",
        name: "Bing",
        search_prefix: "https://www.bing.com/images/search?view=detailv2&iss=sbi&q=imgurl:",
    },
    Engine {
        key: "iqdb",
        name: "IQDB",
        search_prefix: "https://iqdb.org/?url=",
    },
    Engine {
        key: "imgops",
        name: "ImgOps",
        search_prefix: "https://imgops.com/start?url=",
    },
];

static META: PluginMeta = PluginMeta {
    id: "reverse-image-search",
    name: "Reverse Image Search",
    description: "Adds Reverse Image Search to the Apps menu: links that search Google Lens, Yandex, SauceNAO and others for the message's images. Nothing is sent until you open one.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[MessageCommand {
        name: REVERSE_IMAGE_SEARCH,
        description: "Lists search links for every image in the message.",
        icon: None,
    }],
    chat_commands: &[],
    settings: &[
        SettingSpec {
            key: "google_lens",
            description: "Offer Google Lens.",
            kind: SettingKind::Bool { default: true },
        },
        SettingSpec {
            key: "yandex",
            description: "Offer Yandex Images.",
            kind: SettingKind::Bool { default: true },
        },
        SettingSpec {
            key: "saucenao",
            description: "Offer SauceNAO, for art and anime.",
            kind: SettingKind::Bool { default: true },
        },
        SettingSpec {
            key: "tineye",
            description: "Offer TinEye.",
            kind: SettingKind::Bool { default: true },
        },
        SettingSpec {
            key: "bing",
            description: "Offer Bing Visual Search.",
            kind: SettingKind::Bool { default: false },
        },
        SettingSpec {
            key: "iqdb",
            description: "Offer IQDB, for art and anime.",
            kind: SettingKind::Bool { default: false },
        },
        SettingSpec {
            key: "imgops",
            description: "Offer ImgOps, which links to many more engines.",
            kind: SettingKind::Bool { default: false },
        },
    ],
};

#[derive(Debug, PartialEq, Eq)]
struct Image {
    name: String,
    url: String,
}

fn is_image_attachment(attachment: &Value) -> bool {
    let typed_image = attachment
        .get("content_type")
        .and_then(Value::as_str)
        .is_some_and(|kind| kind.starts_with("image/"));
    let named_image = attachment
        .get("filename")
        .and_then(Value::as_str)
        .and_then(|name| name.rsplit_once('.'))
        .is_some_and(|(_, extension)| {
            IMAGE_EXTENSIONS.contains(&extension.to_ascii_lowercase().as_str())
        });

    typed_image || named_image
}

fn images(message: &Value) -> Vec<Image> {
    let list = |key: &str| {
        message
            .get(key)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
    };

    let attachments = list("attachments")
        .filter(|attachment| is_image_attachment(attachment))
        .filter_map(|attachment| {
            Some(Image {
                name: attachment
                    .get("filename")
                    .and_then(Value::as_str)
                    .unwrap_or("image")
                    .to_owned(),
                url: attachment.get("url")?.as_str()?.to_owned(),
            })
        });
    let embedded = list("embeds").flat_map(|embed| {
        ["image", "thumbnail"].into_iter().filter_map(move |key| {
            Some(Image {
                name: "Embedded image".to_owned(),
                url: embed.get(key)?.get("url")?.as_str()?.to_owned(),
            })
        })
    });

    let mut found: Vec<Image> = Vec::new();

    for image in attachments.chain(embedded) {
        if !found.iter().any(|known| known.url == image.url) {
            found.push(image);
        }
    }

    found
}

#[derive(Default)]
pub struct ReverseImageSearch {
    engines: Vec<&'static Engine>,
}

impl ReverseImageSearch {
    fn section(&self, image: &Image) -> String {
        let encoded = percent_encode(&image.url);
        let links: Vec<String> = self
            .engines
            .iter()
            .map(|engine| format!("[{}](<{}{encoded}>)", engine.name, engine.search_prefix))
            .collect();

        format!("**{}**\n{}", image.name, links.join(" · "))
    }
}

impl Plugin for ReverseImageSearch {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn configure(&mut self, settings: &PluginSettings) {
        self.engines = ENGINES
            .iter()
            .filter(|engine| settings.bool(engine.key))
            .collect();
    }

    fn on_message_command(
        &mut self,
        _context: HookContext<'_>,
        invocation: &MessageInvocation<'_>,
    ) -> CommandReply {
        let Some(message) = invocation.message else {
            return CommandReply::text(UNAVAILABLE);
        };

        if self.engines.is_empty() {
            return CommandReply::text(
                "Every search engine is turned off; turn one on in Reverse Image Search's settings.",
            );
        }

        let found = images(message);

        if found.is_empty() {
            return CommandReply::text("This message has no images to search for.");
        }

        let mut sections: Vec<String> = Vec::new();
        let mut used = 0;

        for image in &found {
            let section = self.section(image);

            if used + section.len() > CONTENT_BUDGET {
                break;
            }

            used += section.len() + 2;
            sections.push(section);
        }

        let left_out = found.len() - sections.len();

        if left_out > 0 {
            sections.push(format!(
                "-# {left_out} more image{} did not fit; turn some engines off to list them.",
                if left_out == 1 { "" } else { "s" }
            ));
        }

        CommandReply::text(sections.join("\n\n"))
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use vibecord_plugin_api::{Session, Snowflake};

    use super::*;
    use crate::testing::{configured, context};

    fn search(plugin: &mut ReverseImageSearch, message: Option<&Value>) -> String {
        let session = Session::default();

        plugin
            .on_message_command(
                context(&session),
                &MessageInvocation {
                    command: REVERSE_IMAGE_SEARCH,
                    message_id: Snowflake(1),
                    channel_id: Snowflake(2),
                    guild_id: None,
                    message,
                },
            )
            .content
    }

    #[test]
    fn images_come_from_attachments_and_embeds_once_each() {
        let message = json!({
            "attachments": [
                { "filename": "cat.PNG", "url": "https://cdn.example/cat.png" },
                { "filename": "notes.txt", "url": "https://cdn.example/notes.txt" },
                { "filename": "blob", "content_type": "image/webp", "url": "https://cdn.example/blob" },
            ],
            "embeds": [
                { "image": { "url": "https://site.example/a.jpg" }, "thumbnail": { "url": "https://site.example/a.jpg" } },
            ],
        });

        let urls: Vec<String> = images(&message)
            .into_iter()
            .map(|image| image.url)
            .collect();

        assert_eq!(
            urls,
            [
                "https://cdn.example/cat.png",
                "https://cdn.example/blob",
                "https://site.example/a.jpg"
            ]
        );
    }

    #[test]
    fn each_image_gets_a_link_per_engine_that_is_on() {
        let mut plugin = configured(ReverseImageSearch::default(), json!({}));
        let message = json!({
            "attachments": [{ "filename": "cat.png", "url": "https://cdn.example/cat.png?ex=1&hm=2" }],
        });

        let content = search(&mut plugin, Some(&message));

        assert_eq!(
            content,
            "**cat.png**\n[Google Lens](<https://lens.google.com/uploadbyurl?url=https%3A%2F%2Fcdn.example%2Fcat.png%3Fex%3D1%26hm%3D2>) · [Yandex](<https://yandex.com/images/search?rpt=imageview&url=https%3A%2F%2Fcdn.example%2Fcat.png%3Fex%3D1%26hm%3D2>) · [SauceNAO](<https://saucenao.com/search.php?url=https%3A%2F%2Fcdn.example%2Fcat.png%3Fex%3D1%26hm%3D2>) · [TinEye](<https://tineye.com/search?url=https%3A%2F%2Fcdn.example%2Fcat.png%3Fex%3D1%26hm%3D2>)"
        );
    }

    #[test]
    fn too_many_images_are_counted_rather_than_cut_mid_link() {
        let mut plugin = configured(ReverseImageSearch::default(), json!({}));
        let attachments: Vec<Value> = (0..40)
            .map(|index| json!({ "filename": format!("{index}.png"), "url": format!("https://cdn.example/{index}/{}.png", "x".repeat(60)) }))
            .collect();

        let content = search(&mut plugin, Some(&json!({ "attachments": attachments })));

        assert!(content.len() <= CONTENT_BUDGET + 100);
        assert!(content.ends_with("did not fit; turn some engines off to list them."));
    }

    #[test]
    fn messages_without_images_or_engines_say_so() {
        let mut plugin = configured(ReverseImageSearch::default(), json!({}));

        assert_eq!(
            search(&mut plugin, Some(&json!({ "content": "hi" }))),
            "This message has no images to search for."
        );
        assert_eq!(search(&mut plugin, None), UNAVAILABLE);

        let mut none = configured(
            ReverseImageSearch::default(),
            json!({ "google_lens": false, "yandex": false, "saucenao": false, "tineye": false }),
        );

        assert!(search(&mut none, Some(&json!({}))).starts_with("Every search engine"));
    }
}
