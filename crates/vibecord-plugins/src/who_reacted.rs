use http::Method;
use serde_json::Value;
use vibecord_plugin_api::{
    CommandReply, Fetch, Fetched, HookContext, Invocation, MessageCommand, MessageInvocation,
    Plugin, PluginMeta,
};

use crate::encoding::percent_encode;

const WHO_REACTED: &str = "Who Reacted";
const MAX_REACTIONS: usize = 4;
const REACTORS_PER_EMOJI: usize = 25;
const TAG_PREFIX: &str = "reaction:";
const UNAVAILABLE: &str =
    "Discord no longer has this message (it was deleted, or fetching it failed).";

static META: PluginMeta = PluginMeta {
    id: "who-reacted",
    name: "Who Reacted",
    description: "Adds Who Reacted to the Apps menu: the people behind each reaction on a message.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[MessageCommand {
        name: WHO_REACTED,
        description: "Lists who added each reaction.",
        icon: None,
    }],
    chat_commands: &[],
    settings: &[],
};

#[derive(Clone, Debug, PartialEq, Eq)]
struct Reaction {
    shown: String,
    route_name: String,
    count: u64,
}

fn reactions(message: &Value) -> Vec<Reaction> {
    message
        .get("reactions")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|reaction| {
            let emoji = reaction.get("emoji")?;
            let name = emoji.get("name")?.as_str()?;
            let count = reaction.get("count").and_then(Value::as_u64).unwrap_or(0);

            Some(match emoji.get("id").and_then(Value::as_str) {
                Some(id) => {
                    let animated = emoji.get("animated").and_then(Value::as_bool) == Some(true);

                    Reaction {
                        shown: format!("<{}:{name}:{id}>", if animated { "a" } else { "" }),
                        route_name: percent_encode(&format!("{name}:{id}")),
                        count,
                    }
                }
                None => Reaction {
                    shown: name.to_owned(),
                    route_name: percent_encode(name),
                    count,
                },
            })
        })
        .collect()
}

fn display_name(user: &Value) -> Option<&str> {
    ["global_name", "username"]
        .iter()
        .find_map(|key| user.get(*key).and_then(Value::as_str))
}

pub struct WhoReacted;

impl Plugin for WhoReacted {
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

        let found = reactions(message);

        if found.is_empty() {
            return CommandReply::text("No one has reacted to this message.");
        }

        CommandReply::fetching(
            found
                .iter()
                .take(MAX_REACTIONS)
                .enumerate()
                .map(|(index, reaction)| {
                    Fetch::discord(
                        Method::GET,
                        format!(
                            "/channels/{}/messages/{}/reactions/{}?limit={REACTORS_PER_EMOJI}",
                            invocation.channel_id, invocation.message_id, reaction.route_name
                        ),
                    )
                    .tagged(format!("{TAG_PREFIX}{index}"))
                })
                .collect(),
        )
    }

    fn on_fetched(
        &mut self,
        _context: HookContext<'_>,
        invocation: Invocation<'_>,
        fetched: &[Fetched],
    ) -> CommandReply {
        let Invocation::Message(MessageInvocation {
            message: Some(message),
            ..
        }) = invocation
        else {
            return CommandReply::text(UNAVAILABLE);
        };

        let found = reactions(message);

        let mut sections: Vec<String> = found
            .iter()
            .take(MAX_REACTIONS)
            .enumerate()
            .map(|(index, reaction)| {
                let users = Fetched::tagged(fetched, &format!("{TAG_PREFIX}{index}"))
                    .and_then(Fetched::response)
                    .filter(|response| response.is_success())
                    .and_then(|response| response.json());

                let Some(users) = users else {
                    return format!("{} · Discord did not send who reacted.", reaction.shown);
                };

                let names: Vec<&str> = users
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(display_name)
                    .collect();
                let more = usize::try_from(reaction.count)
                    .unwrap_or(0)
                    .saturating_sub(names.len());
                let mut line = format!("{} · {}", reaction.shown, names.join(", "));

                if more > 0 {
                    line.push_str(&format!(" and {more} more"));
                }

                line
            })
            .collect();

        if found.len() > MAX_REACTIONS {
            sections.push(format!(
                "-# {} more reactions not listed",
                found.len() - MAX_REACTIONS
            ));
        }

        CommandReply::text(sections.join("\n"))
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use vibecord_plugin_api::{FetchResponse, FetchTarget, Session, Snowflake};

    use super::*;
    use crate::testing::context;

    fn message() -> Value {
        json!({
            "reactions": [
                { "count": 3, "emoji": { "name": "👍", "id": null } },
                { "count": 1, "emoji": { "name": "blob", "id": "44", "animated": true } },
            ],
        })
    }

    fn invocation(message: &Value) -> MessageInvocation<'_> {
        MessageInvocation {
            command: WHO_REACTED,
            message_id: Snowflake(9),
            channel_id: Snowflake(50),
            guild_id: None,
            message: Some(message),
        }
    }

    fn answered(tag: &str, users: Value) -> Fetched {
        Fetched {
            fetch: Fetch::discord(Method::GET, "/x").tagged(tag),
            result: Ok(FetchResponse {
                status: 200,
                content_type: Some("application/json".into()),
                body: serde_json::to_vec(&users).unwrap(),
            }),
        }
    }

    #[test]
    fn each_reaction_is_fetched_by_its_route_name() {
        let session = Session::default();
        let message = message();

        let reply = WhoReacted.on_message_command(context(&session), &invocation(&message));

        assert_eq!(
            reply.fetches[0].target,
            FetchTarget::Discord {
                route: "/channels/50/messages/9/reactions/%F0%9F%91%8D?limit=25".into()
            }
        );
        assert_eq!(
            reply.fetches[1].target,
            FetchTarget::Discord {
                route: "/channels/50/messages/9/reactions/blob%3A44?limit=25".into()
            }
        );
    }

    #[test]
    fn reactors_are_named_per_reaction() {
        let session = Session::default();
        let message = message();

        let reply = WhoReacted.on_fetched(
            context(&session),
            Invocation::Message(invocation(&message)),
            &[
                answered(
                    "reaction:0",
                    json!([{ "username": "alice", "global_name": "Alice" }, { "username": "bob" }]),
                ),
                answered("reaction:1", json!([{ "username": "carol" }])),
            ],
        );

        assert_eq!(
            reply.content,
            "👍 · Alice, bob and 1 more\n<a:blob:44> · carol"
        );
    }

    #[test]
    fn a_message_without_reactions_says_so() {
        let session = Session::default();
        let bare = json!({});

        assert_eq!(
            WhoReacted
                .on_message_command(context(&session), &invocation(&bare))
                .content,
            "No one has reacted to this message."
        );
    }
}
