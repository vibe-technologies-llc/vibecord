use serde_json::Value;
use vibecord_plugin_api::{MessageInvocation, Snowflake};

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
