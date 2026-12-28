use http::Method;
use serde_json::Value;
use vibecord_plugin_api::{
    ChatCommand, ChatInvocation, ChatOption, ChatOptionKind, CommandReply, Fetch, Fetched,
    HookContext, Invocation, Plugin, PluginMeta, Snowflake, TimestampStyle,
};
use vibecord_surface::Surface;

use crate::{
    message_search::{self, Order, Searched},
    target,
};

const JUMP_TO_TOP: &str = "jump-to-top";
const FIRST_TAG: &str = "first";
const JUMP_TO: &str = "jump-to";
const WHERE: &str = "where";
const USER: &str = "user";
const LAST: &str = "last message";
const FIRST_OF_USER: &str = "first message of a user";
const LAST_OF_USER: &str = "last message of a user";
const LAST_TAG: &str = "last";
const SEARCH_TAG: &str = "search";

static META: PluginMeta = PluginMeta {
    id: "jump-to-top",
    name: "Jump To Top",
    description: "Adds /jump-to-top, which answers with a link to the first message of the \
                  channel you are in, and /jump-to for its last message or a user's first or \
                  last message there.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[],
    chat_commands: &[
        ChatCommand {
            name: JUMP_TO_TOP,
            description: "Link to the first message of this channel",
            options: &[],
        },
        ChatCommand {
            name: JUMP_TO,
            description: "Link to the last message, or a user's first or last message, of this channel",
            options: &[
                ChatOption {
                    name: WHERE,
                    description: "Which message",
                    kind: ChatOptionKind::Choice {
                        options: &[LAST, FIRST_OF_USER, LAST_OF_USER],
                    },
                    required: true,
                },
                ChatOption {
                    name: USER,
                    description: "Whose message (yours if left out)",
                    kind: ChatOptionKind::User,
                    required: false,
                },
            ],
        },
    ],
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
}

fn first_message(page: &Value) -> Option<Snowflake> {
    page.as_array()?
        .iter()
        .filter_map(|message| Snowflake::field(message, "id"))
        .min()
}

fn wanted_user(context: HookContext<'_>, invocation: &ChatInvocation<'_>) -> Option<Snowflake> {
    invocation.user(USER).or(context.session.user_id)
}

impl JumpToTop {
    fn answer(&self, invocation: &ChatInvocation<'_>, label: &str, message: Snowflake) -> String {
        format!(
            "[{label}](<{}>) · sent {}",
            target::message_link(
                &self.link_host,
                invocation.guild_id,
                invocation.channel_id,
                message
            ),
            message.created_at().markdown(TimestampStyle::ShortDateTime)
        )
    }

    fn jump(context: HookContext<'_>, invocation: &ChatInvocation<'_>) -> CommandReply {
        let order = match invocation.text(WHERE) {
            Some(LAST) => {
                return CommandReply::fetching(vec![
                    Fetch::discord(
                        Method::GET,
                        format!("/channels/{}/messages?limit=1", invocation.channel_id),
                    )
                    .tagged(LAST_TAG),
                ]);
            }

            Some(FIRST_OF_USER) => Order::Oldest,
            Some(LAST_OF_USER) => Order::Newest,
            _ => return CommandReply::text("Pick which message to jump to."),
        };
        let Some(user) = wanted_user(context, invocation) else {
            return CommandReply::text("vibecord does not know your account yet; name a user.");
        };

        CommandReply::fetching(vec![
            message_search::request(
                invocation.guild_id,
                Some(invocation.channel_id),
                invocation.channel_id,
                user,
                order,
            )
            .tagged(SEARCH_TAG),
        ])
    }

    fn jumped(
        &self,
        context: HookContext<'_>,
        invocation: &ChatInvocation<'_>,
        fetched: &[Fetched],
    ) -> CommandReply {
        if let Some(answer) = Fetched::tagged(fetched, LAST_TAG) {
            let Some(page) = answer.success_json() else {
                return CommandReply::text("Discord did not let you read this channel's history.");
            };

            return CommandReply::text(match first_message(&page) {
                Some(last) => self.answer(invocation, "Jump to the last message", last),
                None => "This channel has no messages yet.".to_owned(),
            });
        }

        let Some(user) = wanted_user(context, invocation) else {
            return CommandReply::text("vibecord does not know your account yet; name a user.");
        };
        let found = Fetched::tagged(fetched, SEARCH_TAG).map_or(Searched::Refused, |answer| {
            message_search::read(answer, user)
        });
        let message = match found {
            Searched::Indexing => {
                return CommandReply::text(message_search::STILL_INDEXING);
            }

            Searched::Refused => {
                return CommandReply::text("Discord did not let you search here.");
            }

            Searched::Found(message) => message,
        };
        let label = if invocation.text(WHERE) == Some(FIRST_OF_USER) {
            "Jump to their first message"
        } else {
            "Jump to their last message"
        };

        CommandReply::text(
            message
                .as_ref()
                .and_then(|message| Snowflake::field(message, "id"))
                .map_or_else(
                    || format!("Search found no message by <@{user}> here."),
                    |id| self.answer(invocation, label, id),
                ),
        )
    }
}

impl Plugin for JumpToTop {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn on_chat_command(
        &mut self,
        context: HookContext<'_>,
        invocation: &ChatInvocation<'_>,
    ) -> CommandReply {
        if invocation.command == JUMP_TO {
            return Self::jump(context, invocation);
        }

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
        context: HookContext<'_>,
        invocation: Invocation<'_>,
        fetched: &[Fetched],
    ) -> CommandReply {
        let Invocation::Chat(invocation) = invocation else {
            return CommandReply::text("Run /jump-to-top in the channel to jump in.");
        };

        if invocation.command == JUMP_TO {
            return self.jumped(context, &invocation, fetched);
        }

        let Some(response) = Fetched::tagged(fetched, FIRST_TAG).and_then(Fetched::response) else {
            return CommandReply::text("Discord did not answer; try again.");
        };

        if !response.is_success() {
            return CommandReply::text("Discord did not let you read this channel's history.");
        }

        match response.json().as_ref().and_then(first_message) {
            Some(first) => CommandReply::text(format!(
                "[Jump to the first message](<{}>) · sent {}",
                target::message_link(
                    &self.link_host,
                    invocation.guild_id,
                    invocation.channel_id,
                    first
                ),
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

    fn jumping(
        place: &str,
        user: Option<u64>,
        me: Option<u64>,
        status: u16,
        body: Value,
    ) -> (CommandReply, Option<String>) {
        let session = Session {
            user_id: me.map(Snowflake),
            ..Session::default()
        };
        let mut plugin = JumpToTop::new(&Surface::default());
        let mut options = vec![(WHERE.to_owned(), json!(place))];

        if let Some(user) = user {
            options.push((USER.to_owned(), json!(user.to_string())));
        }

        let invocation = ChatInvocation {
            command: JUMP_TO,
            channel_id: Snowflake(40),
            guild_id: Some(Snowflake(1)),
            options: &options,
        };
        let asked = plugin.on_chat_command(context(&session), &invocation);

        let Some(fetch) = asked.fetches.first() else {
            return (asked, None);
        };
        let FetchTarget::Discord { route } = fetch.target.clone() else {
            panic!("not a Discord fetch");
        };
        let answer = plugin.on_fetched(
            context(&session),
            Invocation::Chat(invocation),
            &[Fetched {
                fetch: fetch.clone(),
                result: Ok(FetchResponse {
                    status,
                    content_type: None,
                    body: body.to_string().into_bytes(),
                }),
            }],
        );

        (answer, Some(route))
    }

    #[test]
    fn the_last_message_is_linked() {
        let (answer, route) = jumping(LAST, None, None, 200, json!([{ "id": "77" }]));

        assert_eq!(route.unwrap(), "/channels/40/messages?limit=1");
        assert!(
            answer
                .content
                .starts_with("[Jump to the last message](<https://discord.com/channels/1/40/77>)")
        );
    }

    #[test]
    fn a_users_first_and_last_messages_are_searched_in_the_channel() {
        let body = json!({ "messages": [[{ "id": "88", "hit": true }]] });

        let (first, first_route) = jumping(FIRST_OF_USER, Some(7), Some(2), 200, body.clone());
        let (last, last_route) = jumping(LAST_OF_USER, None, Some(2), 200, body);

        assert_eq!(
            first_route.unwrap(),
            "/guilds/1/messages/search?author_id=7&sort_by=timestamp&sort_order=asc&include_nsfw=true&channel_id=40"
        );
        assert!(
            last_route
                .unwrap()
                .contains("author_id=2&sort_by=timestamp&sort_order=desc")
        );
        assert!(
            first.content.starts_with(
                "[Jump to their first message](<https://discord.com/channels/1/40/88>)"
            )
        );
        assert!(last.content.starts_with("[Jump to their last message]"));
    }

    #[test]
    fn an_unready_index_and_an_unknown_account_say_so() {
        let (indexing, _) = jumping(LAST_OF_USER, Some(7), None, 202, json!({}));
        let (unknown, route) = jumping(FIRST_OF_USER, None, None, 200, json!({}));

        assert_eq!(indexing.content, message_search::STILL_INDEXING);
        assert!(route.is_none());
        assert!(unknown.content.contains("name a user"));
    }
}
