use http::Method;
use serde_json::Value;
use vibecord_plugin_api::{
    ChatCommand, ChatInvocation, CommandReply, Fetch, Fetched, HookContext, Invocation, Plugin,
    PluginMeta, Snowflake, TimestampStyle,
};
use vibecord_surface::Surface;

const JUMP_TO_TOP: &str = "jump-to-top";
const FIRST_TAG: &str = "first";
const DIRECT_MESSAGES: &str = "@me";

static META: PluginMeta = PluginMeta {
    id: "jump-to-top",
    name: "Jump To Top",
    description: "Adds /jump-to-top, which answers with a link to the first message of the \
                  channel you are in.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[],
    chat_commands: &[ChatCommand {
        name: JUMP_TO_TOP,
        description: "Link to the first message of this channel",
        options: &[],
    }],
    settings: &[],
};

pub struct JumpToTop {
    link_host: String,
}

impl JumpToTop {
    pub fn new(surface: &Surface) -> Self {
        Self {
            link_host: surface.links.canonical.clone(),
        }
    }

    fn link(&self, guild: Option<Snowflake>, channel: Snowflake, message: Snowflake) -> String {
        let place = guild.map_or_else(|| DIRECT_MESSAGES.to_owned(), |guild| guild.to_string());

        format!(
            "https://{}/channels/{place}/{channel}/{message}",
            self.link_host
        )
    }
}

fn first_message(page: &Value) -> Option<Snowflake> {
    page.as_array()?
        .iter()
        .filter_map(|message| Snowflake::field(message, "id"))
        .min()
}

impl Plugin for JumpToTop {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn on_chat_command(
        &mut self,
        _context: HookContext<'_>,
        invocation: &ChatInvocation<'_>,
    ) -> CommandReply {
        CommandReply::fetching(vec![
            Fetch::discord(
                Method::GET,
                format!(
                    "/channels/{}/messages?after=0&limit=1",
                    invocation.channel_id
                ),
            )
            .tagged(FIRST_TAG),
        ])
    }

    fn on_fetched(
        &mut self,
        _context: HookContext<'_>,
        invocation: Invocation<'_>,
        fetched: &[Fetched],
    ) -> CommandReply {
        let Invocation::Chat(invocation) = invocation else {
            return CommandReply::text("Run /jump-to-top in the channel to jump in.");
        };

        let Some(response) = Fetched::tagged(fetched, FIRST_TAG).and_then(Fetched::response) else {
            return CommandReply::text("Discord did not answer; try again.");
        };

        if !response.is_success() {
            return CommandReply::text("Discord did not let you read this channel's history.");
        }

        match response.json().as_ref().and_then(first_message) {
            Some(first) => CommandReply::text(format!(
                "[Jump to the first message](<{}>) · sent {}",
                self.link(invocation.guild_id, invocation.channel_id, first),
                first.created_at().markdown(TimestampStyle::ShortDateTime)
            )),
            None => CommandReply::text("This channel has no messages yet."),
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use vibecord_plugin_api::{FetchResponse, FetchTarget, Session};

    use super::*;
    use crate::testing::context;

    fn invocation(guild: Option<u64>) -> ChatInvocation<'static> {
        ChatInvocation {
            command: JUMP_TO_TOP,
            channel_id: Snowflake(40),
            guild_id: guild.map(Snowflake),
            options: &[],
        }
    }

    fn answered(guild: Option<u64>, status: u16, page: Value) -> String {
        let session = Session::default();
        let mut plugin = JumpToTop::new(&Surface::default());

        let asked = plugin.on_chat_command(context(&session), &invocation(guild));

        assert_eq!(
            asked.fetches[0].target,
            FetchTarget::Discord {
                route: "/channels/40/messages?after=0&limit=1".into()
            }
        );

        let fetched = [Fetched {
            fetch: asked.fetches[0].clone(),
            result: Ok(FetchResponse {
                status,
                content_type: Some("application/json".into()),
                body: page.to_string().into_bytes(),
            }),
        }];

        plugin
            .on_fetched(
                context(&session),
                Invocation::Chat(invocation(guild)),
                &fetched,
            )
            .content
    }

    #[test]
    fn links_the_oldest_message_in_a_server_and_in_a_dm() {
        let first = Snowflake(175_928_847_299_117_063);

        assert_eq!(
            answered(Some(1), 200, json!([{ "id": first.to_string() }])),
            format!(
                "[Jump to the first message](<https://discord.com/channels/1/40/{first}>) · sent {}",
                first.created_at().markdown(TimestampStyle::ShortDateTime)
            )
        );
        assert!(
            answered(None, 200, json!([{ "id": first.to_string() }]))
                .contains(&format!("https://discord.com/channels/@me/40/{first}"))
        );
    }

    #[test]
    fn an_empty_or_refused_history_says_so() {
        assert_eq!(
            answered(Some(1), 200, json!([])),
            "This channel has no messages yet."
        );
        assert_eq!(
            answered(Some(1), 403, json!({ "message": "Missing Access" })),
            "Discord did not let you read this channel's history."
        );
    }
}
