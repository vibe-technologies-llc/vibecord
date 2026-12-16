use serde_json::Value;
use vibecord_plugin_api::{HookContext, Plugin, PluginMeta, RequestFlow, RequestHead, RestRequest};
use vibecord_surface::Surface;

use crate::routes;

const SCHEMES: &[&str] = &["https://", "http://"];
const CHANNELS_PATH: &str = "/channels/";

static META: PluginMeta = PluginMeta {
    id: "normalize-message-links",
    name: "Normalize Message Links",
    description: "Turns Discord message links from the PTB and Canary sites, or the old discordapp.com address, into plain discord.com links in the messages you send.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[],
    chat_commands: &[],
    settings: &[],
};

pub struct NormalizeMessageLinks {
    canonical: String,
    aliases: Vec<String>,
}

impl NormalizeMessageLinks {
    pub fn new(surface: &Surface) -> Self {
        Self {
            canonical: surface.links.canonical.to_ascii_lowercase(),
            aliases: surface
                .links
                .aliases
                .iter()
                .map(|alias| alias.to_ascii_lowercase())
                .collect(),
        }
    }

    fn alias_link_end(&self, candidate: &str) -> Option<usize> {
        let scheme = SCHEMES.iter().find(|scheme| {
            candidate
                .get(..scheme.len())
                .is_some_and(|start| start.eq_ignore_ascii_case(scheme))
        })?;
        let after_scheme = &candidate[scheme.len()..];
        let host_end = after_scheme.find('/')?;

        let host = after_scheme[..host_end].to_ascii_lowercase();
        let path = &after_scheme[host_end..];

        let is_alias = self.aliases.contains(&host);

        (is_alias && path.starts_with(CHANNELS_PATH)).then_some(scheme.len() + host_end)
    }

    fn normalize(&self, text: &str) -> Option<String> {
        let mut output = String::with_capacity(text.len());
        let mut rest = text;
        let mut changed = false;

        while let Some(start) = rest.find("http") {
            output.push_str(&rest[..start]);

            let candidate = &rest[start..];

            match self.alias_link_end(candidate) {
                Some(replaced) => {
                    output.push_str("https://");
                    output.push_str(&self.canonical);
                    rest = &candidate[replaced..];
                    changed = true;
                }

                None => {
                    output.push_str("http");
                    rest = &candidate["http".len()..];
                }
            }
        }

        output.push_str(rest);

        changed.then_some(output)
    }
}

impl Plugin for NormalizeMessageLinks {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn wants_request(&self, head: &RequestHead) -> bool {
        routes::is_message_send(head) || routes::is_message_edit(head)
    }

    fn on_request(&mut self, _context: HookContext<'_>, request: &mut RestRequest) -> RequestFlow {
        let content = request
            .body
            .as_mut()
            .and_then(|body| body.get_mut("content"));

        if let Some(Value::String(text)) = content
            && let Some(normalized) = self.normalize(text)
        {
            *text = normalized;
        }

        RequestFlow::Forward
    }
}

#[cfg(test)]
mod tests {
    use http::Method;
    use serde_json::json;
    use vibecord_plugin_api::Session;

    use super::*;
    use crate::testing::{context, request};

    fn plugin() -> NormalizeMessageLinks {
        NormalizeMessageLinks::new(&Surface::default())
    }

    #[test]
    fn release_channel_links_become_plain_links() {
        assert_eq!(
            plugin()
                .normalize("see https://canary.discord.com/channels/1/2/3 and <http://PTB.discordapp.com/channels/@me/4>")
                .as_deref(),
            Some("see https://discord.com/channels/1/2/3 and <https://discord.com/channels/@me/4>")
        );
    }

    #[test]
    fn other_links_stay() {
        assert_eq!(plugin().normalize("https://discord.com/channels/1/2"), None);
        assert_eq!(
            plugin().normalize("https://canary.discord.com/download"),
            None
        );
        assert_eq!(
            plugin().normalize("https://canary.discord.com.evil.example/channels/1"),
            None
        );
        assert_eq!(plugin().normalize("http is not a link"), None);
    }

    #[test]
    fn outgoing_messages_are_normalized() {
        let session = Session::default();
        let mut send = request(
            Method::PATCH,
            "/api/v9/channels/1/messages/2",
            json!({ "content": "https://ptb.discord.com/channels/1/2/3" }),
        );
        let mut plugin = plugin();

        assert!(plugin.wants_request(&send.head));

        plugin.on_request(context(&session), &mut send);

        assert_eq!(
            send.body.unwrap()["content"],
            json!("https://discord.com/channels/1/2/3")
        );
    }
}
