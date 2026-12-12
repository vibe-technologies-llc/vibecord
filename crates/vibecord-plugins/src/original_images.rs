use http::Method;
use vibecord_plugin_api::{HookContext, Plugin, PluginMeta, RequestHead};
use vibecord_surface::Surface;

const RESIZE_PARAMETERS: &[&str] = &["width", "height"];
const QUALITY: &str = "quality";
const LOSSLESS: &str = "quality=lossless";
const IMAGE_ROUTES: &[&str] = &["/attachments/", "/ephemeral-attachments/", "/external/"];

static META: PluginMeta = PluginMeta {
    id: "original-images",
    name: "Original Images",
    description: "Loads images in chat at their original resolution instead of the resized copies the client asks for. Every image then passes through vibecord; takes effect at the next launch.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    settings: &[],
    message_commands: &[],
    chat_commands: &[],
};

pub struct OriginalImages {
    media_proxy: String,
}

impl OriginalImages {
    pub fn new(surface: &Surface) -> Self {
        Self {
            media_proxy: surface.media.media_proxy.clone(),
        }
    }
}

fn parameter_name(pair: &str) -> &str {
    pair.split_once('=').map_or(pair, |(name, _)| name)
}

fn is_resized(query: &str) -> bool {
    query
        .split('&')
        .any(|pair| RESIZE_PARAMETERS.contains(&parameter_name(pair)))
}

fn full_size(query: &str) -> Option<String> {
    let mut pairs: Vec<&str> = query
        .split('&')
        .filter(|pair| !pair.is_empty() && !RESIZE_PARAMETERS.contains(&parameter_name(pair)))
        .collect();

    if !pairs.iter().any(|pair| parameter_name(pair) == QUALITY) {
        pairs.push(LOSSLESS);
    }

    Some(pairs.join("&")).filter(|query| !query.is_empty())
}

impl Plugin for OriginalImages {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn intercept_hosts(&self) -> Vec<String> {
        vec![self.media_proxy.clone()]
    }

    fn wants_request_target(&self, head: &RequestHead) -> bool {
        head.method == Method::GET
            && head.host == self.media_proxy
            && IMAGE_ROUTES
                .iter()
                .any(|route| head.path.starts_with(route))
            && head.query.as_deref().is_some_and(is_resized)
    }

    fn on_request_target(&mut self, _context: HookContext<'_>, head: &mut RequestHead) {
        head.query = head.query.as_deref().and_then(full_size);
    }
}

#[cfg(test)]
mod tests {
    use vibecord_plugin_api::Session;

    use super::*;
    use crate::testing::context;

    fn media(path: &str, query: Option<&str>) -> RequestHead {
        RequestHead {
            method: Method::GET,
            host: "media.discordapp.net".into(),
            path: path.into(),
            query: query.map(str::to_owned),
        }
    }

    #[test]
    fn resized_attachments_ask_for_the_original() {
        let session = Session::default();
        let mut plugin = OriginalImages::new(&Surface::default());
        let mut head = media(
            "/attachments/1/2/cat.png",
            Some("ex=6&is=7&hm=abc&width=400&height=300&format=webp"),
        );

        assert!(plugin.wants_request_target(&head));

        plugin.on_request_target(context(&session), &mut head);

        assert_eq!(
            head.query.as_deref(),
            Some("ex=6&is=7&hm=abc&format=webp&quality=lossless")
        );
        assert_eq!(plugin.intercept_hosts(), vec!["media.discordapp.net"]);
    }

    #[test]
    fn other_requests_are_left_alone() {
        let plugin = OriginalImages::new(&Surface::default());
        let mut avatar = media("/avatars/1/a.webp", Some("size=128"));

        assert!(!plugin.wants_request_target(&avatar));
        assert!(!plugin.wants_request_target(&media("/attachments/1/2/a.png", Some("ex=1"))));
        assert!(!plugin.wants_request_target(&media("/attachments/1/2/a.png", None)));

        avatar.host = "discord.com".into();
        avatar.path = "/attachments/1/2/a.png".into();
        avatar.query = Some("width=1".into());

        assert!(!plugin.wants_request_target(&avatar));
    }

    #[test]
    fn an_existing_quality_is_kept() {
        assert_eq!(
            full_size("width=10&quality=high").as_deref(),
            Some("quality=high")
        );
        assert_eq!(full_size("width=10").as_deref(), Some(LOSSLESS));
    }
}
