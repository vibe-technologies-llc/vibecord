use http::Method;
use serde_json::Value;
use vibecord_plugin_api::{
    CommandReply, Fetch, Fetched, HookContext, Invocation, MessageCommand, MessageInvocation,
    Plugin, PluginMeta, PluginSettings, SettingSpec, Snowflake, Timestamp, TimestampStyle,
};

const FRIENDS_SINCE: &str = "Friends Since";
const RELATIONSHIPS_TAG: &str = "relationships";
const FRIEND: u64 = 1;
const SHOW_RANK: &str = "show_rank";
const MILLIS_PER_DAY: i64 = 86_400_000;
const RANKS_BY_DAYS: [(i64, &str); 5] = [
    (5 * 365, "Besties"),
    (2 * 365, "Royal"),
    (365, "Star"),
    (90, "Burning"),
    (30, "Blooming"),
];
const NEWEST_RANK: &str = "Sprout";
const UNAVAILABLE: &str =
    "Discord no longer has this message (it was deleted, or fetching it failed).";

static META: PluginMeta = PluginMeta {
    id: "friends-since",
    name: "Friends Since",
    description: "Adds Friends Since to the Apps menu: since when you and a message's author have been friends.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[MessageCommand {
        name: FRIENDS_SINCE,
        description: "Says since when you are friends with the author.",
        icon: None,
    }],
    chat_commands: &[],
    settings: &[SettingSpec::bool(
        SHOW_RANK,
        "Add a rank by how long you have been friends",
        true,
    )],
};

#[derive(Default)]
pub struct FriendsSince {
    show_rank: bool,
}

fn rank(since: Timestamp, now: Timestamp) -> &'static str {
    let days = (now.unix_millis - since.unix_millis).div_euclid(MILLIS_PER_DAY);

    RANKS_BY_DAYS
        .iter()
        .find(|(least, _)| days >= *least)
        .map_or(NEWEST_RANK, |(_, name)| name)
}

fn author(invocation: &MessageInvocation<'_>) -> Option<(Snowflake, String)> {
    let author = invocation.message?.get("author")?;
    let id = Snowflake::field(author, "id")?;
    let name = ["global_name", "username"]
        .iter()
        .find_map(|key| author.get(*key).and_then(Value::as_str))
        .unwrap_or("them")
        .to_owned();

    Some((id, name))
}

fn friendship(relationships: &Value, user: Snowflake) -> Option<Option<Timestamp>> {
    let relationship = relationships.as_array()?.iter().find(|relationship| {
        Snowflake::field(relationship, "id").or_else(|| {
            relationship
                .get("user")
                .and_then(|user| Snowflake::field(user, "id"))
        }) == Some(user)
    })?;

    (relationship.get("type").and_then(Value::as_u64) == Some(FRIEND)).then(|| {
        relationship
            .get("since")
            .and_then(Value::as_str)
            .and_then(Timestamp::parse_iso8601)
    })
}

impl Plugin for FriendsSince {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn configure(&mut self, settings: &PluginSettings) {
        self.show_rank = settings.bool(SHOW_RANK);
    }

    fn on_message_command(
        &mut self,
        context: HookContext<'_>,
        invocation: &MessageInvocation<'_>,
    ) -> CommandReply {
        let Some((id, _)) = author(invocation) else {
            return CommandReply::text(UNAVAILABLE);
        };

        if context.session.is_self(id) {
            return CommandReply::text("That is your own message.");
        }

        CommandReply::fetching(vec![
            Fetch::discord(Method::GET, "/users/@me/relationships").tagged(RELATIONSHIPS_TAG),
        ])
    }

    fn on_fetched(
        &mut self,
        context: HookContext<'_>,
        invocation: Invocation<'_>,
        fetched: &[Fetched],
    ) -> CommandReply {
        let Invocation::Message(invocation) = invocation else {
            return CommandReply::default();
        };
        let Some((id, name)) = author(&invocation) else {
            return CommandReply::text(UNAVAILABLE);
        };

        let relationships = Fetched::tagged(fetched, RELATIONSHIPS_TAG)
            .and_then(Fetched::response)
            .filter(|response| response.is_success())
            .and_then(|response| response.json());

        let Some(relationships) = relationships else {
            return CommandReply::text("Discord did not send your friends list.");
        };

        CommandReply::text(match friendship(&relationships, id) {
            Some(Some(since)) => {
                let mut answer = format!(
                    "You and **{name}** have been friends since {} ({}).",
                    since.markdown(TimestampStyle::ShortDateTime),
                    since.markdown(TimestampStyle::Relative)
                );

                if self.show_rank {
                    answer.push_str(&format!(
                        "\nFriendship rank: **{}**",
                        rank(since, context.now)
                    ));
                }

                answer
            }

            Some(None) => {
                format!("You and **{name}** are friends, but Discord did not say since when.")
            }

            None => format!("You and **{name}** are not friends."),
        })
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use vibecord_plugin_api::{FetchResponse, Session};

    use super::*;
    use crate::testing::{NOW, configured, context};

    fn invocation(message: &Value) -> MessageInvocation<'_> {
        MessageInvocation {
            command: FRIENDS_SINCE,
            message_id: Snowflake(1),
            channel_id: Snowflake(2),
            guild_id: None,
            message: Some(message),
        }
    }

    fn plugin(settings: Value) -> FriendsSince {
        configured(FriendsSince::default(), settings)
    }

    fn answer(message: &Value, relationships: Value) -> String {
        answered(plugin(json!({ SHOW_RANK: false })), message, relationships)
    }

    fn answered(mut plugin: FriendsSince, message: &Value, relationships: Value) -> String {
        let session = Session::default();

        plugin
            .on_fetched(
                context(&session),
                Invocation::Message(invocation(message)),
                &[Fetched {
                    fetch: Fetch::discord(Method::GET, "/users/@me/relationships")
                        .tagged(RELATIONSHIPS_TAG),
                    result: Ok(FetchResponse {
                        status: 200,
                        content_type: Some("application/json".into()),
                        body: serde_json::to_vec(&relationships).unwrap(),
                    }),
                }],
            )
            .content
    }

    #[test]
    fn the_friendship_date_is_given() {
        let message =
            json!({ "author": { "id": "7", "username": "alice", "global_name": "Alice" } });

        assert_eq!(
            answer(
                &message,
                json!([
                    { "id": "8", "type": 1, "since": "2020-01-01T00:00:00+00:00" },
                    { "id": "7", "type": 1, "since": "2025-12-10T21:33:20.000000+00:00" },
                ])
            ),
            "You and **Alice** have been friends since <t:1765402400:f> (<t:1765402400:R>)."
        );
        assert_eq!(
            answer(&message, json!([{ "id": "7", "type": 2 }])),
            "You and **Alice** are not friends."
        );
        assert_eq!(
            answer(&message, json!([])),
            "You and **Alice** are not friends."
        );
    }

    #[test]
    fn the_rank_follows_the_length_of_the_friendship() {
        let ago = |millis| Timestamp::from_unix_millis(NOW.unix_millis - millis);

        for (days, before, from) in [
            (30, "Sprout", "Blooming"),
            (90, "Blooming", "Burning"),
            (365, "Burning", "Star"),
            (730, "Star", "Royal"),
            (1825, "Royal", "Besties"),
        ] {
            assert_eq!(rank(ago(days * MILLIS_PER_DAY - 1), NOW), before);
            assert_eq!(rank(ago(days * MILLIS_PER_DAY), NOW), from);
        }

        assert_eq!(rank(ago(0), NOW), "Sprout");
        assert_eq!(rank(ago(-MILLIS_PER_DAY), NOW), "Sprout");
    }

    #[test]
    fn the_rank_is_shown_unless_turned_off() {
        let message = json!({ "author": { "id": "7" } });
        let friends = json!([{ "id": "7", "type": 1, "since": "2000-01-01T00:00:00+00:00" }]);

        let shown = answered(plugin(json!({})), &message, friends.clone());
        let hidden = answer(&message, friends);

        assert!(shown.ends_with(").\nFriendship rank: **Besties**"));
        assert!(hidden.ends_with(")."));
    }

    #[test]
    fn own_and_missing_messages_need_no_fetch() {
        let own = Session {
            user_id: Some(Snowflake(7)),
            ..Session::default()
        };
        let message = json!({ "author": { "id": "7" } });

        assert_eq!(
            plugin(json!({}))
                .on_message_command(context(&own), &invocation(&message))
                .content,
            "That is your own message."
        );
        assert!(
            plugin(json!({}))
                .on_message_command(context(&Session::default()), &invocation(&message))
                .is_deferred()
        );
    }
}
