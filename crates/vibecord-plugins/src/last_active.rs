use vibecord_plugin_api::{
    CommandReply, Fetched, HookContext, Invocation, MessageCommand, MessageInvocation, Plugin,
    PluginMeta, Snowflake, TimestampStyle,
};
use vibecord_surface::Surface;

use crate::{
    message_search::{self, Order, Searched},
    target,
};

const LAST_ACTIVE: &str = "Last Active";
const SEARCH_TAG: &str = "search";

static META: PluginMeta = PluginMeta {
    id: "last-active",
    name: "Last Active",
    description: "Adds Last Active to the Apps menu, which links the newest message of the author in the server, or in the direct message.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[MessageCommand {
        name: LAST_ACTIVE,
        description: "Links the author's newest message.",
        icon: None,
    }],
    chat_commands: &[],
    settings: &[],
};

pub struct LastActive {
    link_host: String,
}

impl LastActive {
    pub fn new(surface: &Surface) -> Self {
        Self {
            link_host: surface.links.canonical.clone(),
        }
    }

    fn answer(
        &self,
        invocation: &MessageInvocation<'_>,
        author: Snowflake,
        found: Searched,
    ) -> String {
        let message = match found {
            Searched::Indexing => return message_search::STILL_INDEXING.to_owned(),
            Searched::Refused => return "Discord did not let you search here.".to_owned(),
            Searched::Found(message) => message,
        };
        let newest = message.as_ref().and_then(|message| {
            Some((
                Snowflake::field(message, "id")?,
                Snowflake::field(message, "channel_id")?,
            ))
        });
        let Some((id, channel)) = newest else {
            return format!("Search found no message by <@{author}>.");
        };

        format!(
            "[Last message of <@{author}>](<{}>) · {}",
            target::message_link(&self.link_host, invocation.guild_id, channel, id),
            id.created_at().markdown(TimestampStyle::Relative)
        )
    }
}

impl Plugin for LastActive {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn on_message_command(
        &mut self,
        _context: HookContext<'_>,
        invocation: &MessageInvocation<'_>,
    ) -> CommandReply {
        let Some(author) = target::author_of(invocation) else {
            return CommandReply::text(target::UNAVAILABLE);
        };

        CommandReply::fetching(vec![
            message_search::request(
                invocation.guild_id,
                None,
                invocation.channel_id,
                author,
                Order::Newest,
            )
            .tagged(SEARCH_TAG),
        ])
    }

    fn on_fetched(
        &mut self,
        _context: HookContext<'_>,
        invocation: Invocation<'_>,
        fetched: &[Fetched],
    ) -> CommandReply {
        let Invocation::Message(invocation) = invocation else {
            return CommandReply::text(target::UNAVAILABLE);
        };
        let Some(author) = target::author_of(&invocation) else {
            return CommandReply::text(target::UNAVAILABLE);
        };
        let found = Fetched::tagged(fetched, SEARCH_TAG).map_or(Searched::Refused, |answer| {
            message_search::read(answer, author)
        });

        CommandReply::text(self.answer(&invocation, author, found))
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};
    use vibecord_plugin_api::{Fetch, FetchResponse, FetchTarget, Session};

    use super::*;
    use crate::testing::context;

    fn run(status: u16, body: Value) -> (Fetch, String) {
        let session = Session::default();
        let message = json!({ "author": { "id": "7" } });
        let invocation = MessageInvocation {
            command: LAST_ACTIVE,
            message_id: Snowflake(9),
            channel_id: Snowflake(5),
            guild_id: Some(Snowflake(1)),
            message: Some(&message),
        };
        let mut plugin = LastActive::new(&Surface::default());

        let fetch = plugin
            .on_message_command(context(&session), &invocation)
            .fetches
            .remove(0);
        let answer = plugin.on_fetched(
            context(&session),
            Invocation::Message(invocation),
            &[Fetched {
                fetch: fetch.clone(),
                result: Ok(FetchResponse {
                    status,
                    content_type: None,
                    body: body.to_string().into_bytes(),
                }),
            }],
        );

        (fetch, answer.content)
    }

    #[test]
    fn the_newest_message_in_the_server_is_linked() {
        let id = Snowflake(175_928_847_299_117_063);
        let body =
            json!({ "messages": [[{ "id": id.to_string(), "channel_id": "33", "hit": true }]] });

        let (fetch, answer) = run(200, body);

        assert_eq!(
            fetch.target,
            FetchTarget::Discord {
                route: "/guilds/1/messages/search?author_id=7&sort_by=timestamp&sort_order=desc&include_nsfw=true".into()
            }
        );
        assert_eq!(
            answer,
            format!(
                "[Last message of <@7>](<https://discord.com/channels/1/33/{id}>) · {}",
                id.created_at().markdown(TimestampStyle::Relative)
            )
        );
    }

    #[test]
    fn an_unready_index_nothing_found_and_refusals_say_so() {
        assert_eq!(run(202, json!({})).1, message_search::STILL_INDEXING);
        assert_eq!(
            run(200, json!({ "messages": [] })).1,
            "Search found no message by <@7>."
        );
        assert_eq!(
            run(403, json!({})).1,
            "Discord did not let you search here."
        );
    }
}
