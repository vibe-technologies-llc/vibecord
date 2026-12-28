use http::Method;
use serde_json::Value;
use vibecord_plugin_api::{
    CommandReply, Fetch, Fetched, HookContext, Invocation, MessageCommand, MessageInvocation,
    Plugin, PluginMeta, Snowflake,
};
use vibecord_surface::Surface;

use crate::target;

const FIND: &str = "Find Reply";
const PAGE_TAG: &str = "page";
const PAGE_SIZE: usize = 100;
const MAX_PAGES: u32 = 4;
const DEFAULT_REFERENCE: u64 = 0;

static META: PluginMeta = PluginMeta {
    id: "find-reply",
    name: "Find Reply",
    description: "Adds Find Reply to the Apps menu, which links the first reply to the message.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[MessageCommand {
        name: FIND,
        description: "Links the first reply to the message.",
        icon: None,
    }],
    chat_commands: &[],
    settings: &[],
};

pub struct FindReply {
    link_host: String,
}

impl FindReply {
    pub fn new(surface: &Surface) -> Self {
        Self {
            link_host: surface.links.canonical.clone(),
        }
    }
}

fn page(channel: Snowflake, after: Snowflake, number: u32) -> Fetch {
    Fetch::discord(
        Method::GET,
        format!("/channels/{channel}/messages?after={after}&limit={PAGE_SIZE}"),
    )
    .tagged(format!("{PAGE_TAG}:{number}"))
}

fn is_reply_to(message: &Value, replied: Snowflake) -> bool {
    message.get("message_reference").is_some_and(|reference| {
        reference
            .get("type")
            .and_then(Value::as_u64)
            .unwrap_or(DEFAULT_REFERENCE)
            == DEFAULT_REFERENCE
            && Snowflake::field(reference, "message_id") == Some(replied)
    })
}

impl Plugin for FindReply {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn on_message_command(
        &mut self,
        _context: HookContext<'_>,
        invocation: &MessageInvocation<'_>,
    ) -> CommandReply {
        CommandReply::fetching(vec![page(invocation.channel_id, invocation.message_id, 1)])
    }

    fn wants_command_target(&self, _command: &str, _message: Snowflake) -> bool {
        false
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
        let answered = fetched.iter().find_map(|answer| {
            let number: u32 = answer
                .fetch
                .tag
                .strip_prefix(PAGE_TAG)?
                .strip_prefix(':')?
                .parse()
                .ok()?;

            Some((number, answer.success_json()?))
        });
        let Some((number, Value::Array(messages))) = answered else {
            return CommandReply::text("Discord did not let you read this channel's history.");
        };

        let reply = messages
            .iter()
            .filter(|message| is_reply_to(message, invocation.message_id))
            .filter_map(|message| Snowflake::field(message, "id"))
            .min();

        if let Some(reply) = reply {
            return CommandReply::text(format!(
                "[Jump to the first reply](<{}>)",
                target::message_link(
                    &self.link_host,
                    invocation.guild_id,
                    invocation.channel_id,
                    reply
                )
            ));
        }

        let newest = messages
            .iter()
            .filter_map(|message| Snowflake::field(message, "id"))
            .max();

        match newest {
            Some(newest) if messages.len() >= PAGE_SIZE && number < MAX_PAGES => {
                CommandReply::fetching(vec![page(invocation.channel_id, newest, number + 1)])
            }

            _ if messages.len() >= PAGE_SIZE => CommandReply::text(format!(
                "No reply in the {} messages after this one.",
                PAGE_SIZE as u32 * MAX_PAGES
            )),
            _ => CommandReply::text("Nobody has replied to this message."),
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use vibecord_plugin_api::{FetchResponse, FetchTarget, Session};

    use super::*;
    use crate::testing::context;

    fn invocation() -> MessageInvocation<'static> {
        MessageInvocation {
            command: FIND,
            message_id: Snowflake(10),
            channel_id: Snowflake(5),
            guild_id: Some(Snowflake(1)),
            message: None,
        }
    }

    fn answer(fetch: &Fetch, status: u16, body: Value) -> Fetched {
        Fetched {
            fetch: fetch.clone(),
            result: Ok(FetchResponse {
                status,
                content_type: None,
                body: body.to_string().into_bytes(),
            }),
        }
    }

    fn run(plugin: &mut FindReply, fetch: &Fetch, status: u16, body: Value) -> CommandReply {
        let session = Session::default();

        plugin.on_fetched(
            context(&session),
            Invocation::Message(invocation()),
            &[answer(fetch, status, body)],
        )
    }

    fn first_fetch(plugin: &mut FindReply) -> Fetch {
        let session = Session::default();

        plugin
            .on_message_command(context(&session), &invocation())
            .fetches
            .remove(0)
    }

    fn filler(from: u64) -> Value {
        Value::Array(
            (from..from + PAGE_SIZE as u64)
                .map(|id| json!({ "id": id.to_string() }))
                .collect(),
        )
    }

    #[test]
    fn the_earliest_reply_is_linked() {
        let mut plugin = FindReply::new(&Surface::default());

        let fetch = first_fetch(&mut plugin);

        assert_eq!(
            fetch.target,
            FetchTarget::Discord {
                route: "/channels/5/messages?after=10&limit=100".into()
            }
        );

        let page = json!([
            { "id": "14", "message_reference": { "message_id": "10" } },
            { "id": "13", "message_reference": { "type": 1, "message_id": "10" } },
            { "id": "12", "message_reference": { "type": 0, "message_id": "10" } },
            { "id": "11" },
        ]);

        assert_eq!(
            run(&mut plugin, &fetch, 200, page).content,
            "[Jump to the first reply](<https://discord.com/channels/1/5/12>)"
        );
    }

    #[test]
    fn full_pages_are_followed_up_to_the_round_limit() {
        let mut plugin = FindReply::new(&Surface::default());

        let mut fetch = first_fetch(&mut plugin);

        for round in 1..MAX_PAGES {
            let mut reply = run(&mut plugin, &fetch, 200, filler(u64::from(round) * 1000));

            fetch = reply.fetches.remove(0);
        }

        assert_eq!(
            run(&mut plugin, &fetch, 200, filler(9000)).content,
            "No reply in the 400 messages after this one."
        );
    }

    #[test]
    fn no_reply_and_refusals_say_so() {
        let mut plugin = FindReply::new(&Surface::default());

        let fetch = first_fetch(&mut plugin);

        assert_eq!(
            run(&mut plugin, &fetch, 200, json!([])).content,
            "Nobody has replied to this message."
        );
        assert_eq!(
            run(&mut plugin, &fetch, 403, json!({})).content,
            "Discord did not let you read this channel's history."
        );
    }
}
