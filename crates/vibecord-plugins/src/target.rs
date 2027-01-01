use serde_json::Value;
use vibecord_plugin_api::{MessageInvocation, Snowflake};
use vibecord_surface::Surface;

pub const UNAVAILABLE: &str =
    "Discord no longer has this message (it was deleted, or fetching it failed).";

const DIRECT_MESSAGES: &str = "@me";

pub fn author_of(invocation: &MessageInvocation<'_>) -> Option<Snowflake> {
    invocation
        .message?
        .get("author")
        .and_then(|author: &Value| Snowflake::field(author, "id"))
}

pub fn channel_id(text: &str) -> Option<Snowflake> {
    text.trim()
        .trim_start_matches("<#")
        .trim_end_matches('>')
        .parse()
        .ok()
}

pub fn link_hosts(surface: &Surface) -> Vec<String> {
    std::iter::once(&surface.links.canonical)
        .chain(&surface.links.aliases)
        .cloned()
        .collect()
}

fn linked_channel(text: &str, link_hosts: &[String]) -> Option<Snowflake> {
    let link = text.trim().trim_start_matches('<').trim_end_matches('>');
    let (host, path) = link.strip_prefix("https://")?.split_once('/')?;

    if !link_hosts
        .iter()
        .any(|known| known.eq_ignore_ascii_case(host))
    {
        return None;
    }

    path.strip_prefix("channels/")?
        .split(['/', '?'])
        .nth(1)?
        .parse()
        .ok()
}

pub fn channel_reference(text: &str, link_hosts: &[String]) -> Option<Snowflake> {
    channel_id(text).or_else(|| linked_channel(text, link_hosts))
}

pub fn message_link(
    host: &str,
    guild: Option<Snowflake>,
    channel: Snowflake,
    message: Snowflake,
) -> String {
    let place = guild.map_or_else(|| DIRECT_MESSAGES.to_owned(), |guild| guild.to_string());

    format!("https://{host}/channels/{place}/{channel}/{message}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn channels_are_read_from_ids_mentions_and_links() {
        let hosts = link_hosts(&Surface::default());

        for text in [
            "200",
            "<#200>",
            "https://discord.com/channels/7/200",
            "<https://PTB.discord.com/channels/@me/200/300>",
        ] {
            assert_eq!(channel_reference(text, &hosts), Some(Snowflake(200)));
        }

        for text in ["general", "https://example.com/channels/7/200"] {
            assert_eq!(channel_reference(text, &hosts), None);
        }
    }

    #[test]
    fn links_name_the_server_or_direct_messages() {
        assert_eq!(
            message_link(
                "discord.com",
                Some(Snowflake(1)),
                Snowflake(2),
                Snowflake(3)
            ),
            "https://discord.com/channels/1/2/3"
        );
        assert_eq!(
            message_link("discord.com", None, Snowflake(2), Snowflake(3)),
            "https://discord.com/channels/@me/2/3"
        );
    }
}
