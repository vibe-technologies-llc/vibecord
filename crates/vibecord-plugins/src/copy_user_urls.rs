use vibecord_plugin_api::{
    CommandReply, HookContext, MessageCommand, MessageInvocation, Plugin, PluginMeta, Snowflake,
};
use vibecord_surface::Surface;

const USER_LINK: &str = "User Link";
const UNAVAILABLE: &str =
    "Discord no longer has this message (it was deleted, or fetching it failed).";

static META: PluginMeta = PluginMeta {
    id: "copy-user-urls",
    name: "Copy User URLs",
    description: "Adds User Link to the Apps menu: the message author's profile link, ready to copy.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[MessageCommand {
        name: USER_LINK,
        description: "Shows the author's profile link to copy.",
        icon: None,
    }],
    chat_commands: &[],
    settings: &[],
};

pub struct CopyUserUrls {
    link_host: String,
}

impl CopyUserUrls {
    pub fn new(surface: &Surface) -> Self {
        Self {
            link_host: surface.links.canonical.clone(),
        }
    }
}

impl Plugin for CopyUserUrls {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn on_message_command(
        &mut self,
        _context: HookContext<'_>,
        invocation: &MessageInvocation<'_>,
    ) -> CommandReply {
        let Some(author) = invocation
            .message
            .and_then(|message| message.get("author"))
            .and_then(|author| Snowflake::field(author, "id"))
        else {
            return CommandReply::text(UNAVAILABLE);
        };

        let url = format!("https://{}/users/{author}", self.link_host);

        CommandReply::text(format!("<@{author}>\n```\n{url}\n```"))
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use vibecord_plugin_api::Session;

    use super::*;
    use crate::testing::context;

    #[test]
    fn the_authors_profile_link_is_shown_to_copy() {
        let session = Session::default();
        let message = json!({ "id": "9", "author": { "id": "7" } });
        let mut plugin = CopyUserUrls::new(&Surface::default());

        let reply = plugin.on_message_command(
            context(&session),
            &MessageInvocation {
                command: USER_LINK,
                message_id: Snowflake(9),
                channel_id: Snowflake(5),
                guild_id: None,
                message: Some(&message),
            },
        );

        assert_eq!(reply.content, "<@7>\n```\nhttps://discord.com/users/7\n```");
    }
}
