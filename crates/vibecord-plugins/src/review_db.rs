use std::collections::HashSet;

use http::Method;
use serde_json::Value;
use vibecord_plugin_api::{
    ChatCommand, ChatInvocation, CommandReply, Fetch, Fetched, HookContext, Invocation,
    MessageCommand, MessageInvocation, Plugin, PluginMeta, PluginSettings, SettingSpec, Snowflake,
    Timestamp, TimestampStyle,
};

const USER_REVIEWS: &str = "User Reviews";
const SERVER_REVIEWS: &str = "server-reviews";
const SERVICE: &str = "service_url";
const DEFAULT_SERVICE: &str = "https://manti.vendicated.dev/api/reviewdb";
const REVIEWS_TAG: &str = "reviews";
const SYSTEM_REVIEW: u64 = 3;
const MAX_REVIEWS: usize = 10;
const MAX_COMMENT_CHARS: usize = 300;
const UNAVAILABLE: &str =
    "Discord no longer has this message (it was deleted, or fetching it failed).";

static META: PluginMeta = PluginMeta {
    id: "review-db",
    name: "ReviewDB",
    description: "Adds User Reviews to the Apps menu and /server-reviews: what people wrote about a user or server on ReviewDB. The id is sent to ReviewDB (manti.vendicated.dev) when you use them.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[MessageCommand {
        name: USER_REVIEWS,
        description: "Shows the author's ReviewDB reviews.",
        icon: None,
    }],
    chat_commands: &[ChatCommand {
        name: SERVER_REVIEWS,
        description: "Show this server's ReviewDB reviews",
        options: &[],
    }],
    settings: &[
        SettingSpec::text(
            SERVICE,
            "The ReviewDB API the ids are sent to.",
            DEFAULT_SERVICE,
        ),
        SettingSpec::bool(
            "hide_blocked",
            "Leave out reviews written by people you blocked.",
            false,
        ),
        SettingSpec::bool(
            "hide_times",
            "Leave out when each review was written.",
            false,
        ),
    ],
};

pub struct ReviewDb {
    service: String,
    hide_blocked: bool,
    hide_times: bool,
}

impl Default for ReviewDb {
    fn default() -> Self {
        Self {
            service: DEFAULT_SERVICE.to_owned(),
            hide_blocked: false,
            hide_times: false,
        }
    }
}

impl ReviewDb {
    fn fetch(&self, subject: Snowflake) -> CommandReply {
        CommandReply::fetching(vec![
            Fetch::web(
                Method::GET,
                format!(
                    "{}/users/{subject}/reviews?flags=0&offset=0",
                    self.service.trim_end_matches('/')
                ),
            )
            .tagged(REVIEWS_TAG),
        ])
    }
}

fn clipped(comment: &str) -> String {
    let flattened = comment.split_whitespace().collect::<Vec<_>>().join(" ");

    if flattened.chars().count() <= MAX_COMMENT_CHARS {
        return flattened;
    }

    let mut cut: String = flattened.chars().take(MAX_COMMENT_CHARS).collect();

    cut.push('…');
    cut
}

fn sender_of(review: &Value) -> Option<Snowflake> {
    review
        .get("sender")
        .and_then(|sender| Snowflake::field(sender, "discordID"))
}

fn describe(answer: &Value, blocked: &HashSet<Snowflake>, hide_times: bool) -> String {
    let written: Vec<&Value> = answer
        .get("reviews")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|review| review.get("type").and_then(Value::as_u64) != Some(SYSTEM_REVIEW))
        .collect();
    let reviews: Vec<&Value> = written
        .iter()
        .copied()
        .filter(|review| sender_of(review).is_none_or(|sender| !blocked.contains(&sender)))
        .collect();

    if reviews.is_empty() && !written.is_empty() {
        return "Every review here is from someone you blocked.".to_owned();
    }

    if reviews.is_empty() {
        return "No one has reviewed them on ReviewDB yet.".to_owned();
    }

    let mut lines: Vec<String> = reviews
        .iter()
        .take(MAX_REVIEWS)
        .map(|review| {
            let sender = review
                .get("sender")
                .and_then(|sender| sender.get("username"))
                .and_then(Value::as_str)
                .unwrap_or("someone");
            let when = review
                .get("timestamp")
                .and_then(Value::as_i64)
                .filter(|seconds| !hide_times && *seconds > 0)
                .map(|seconds| {
                    format!(
                        " · {}",
                        Timestamp::from_unix_millis(seconds.saturating_mul(1000))
                            .markdown(TimestampStyle::Relative)
                    )
                })
                .unwrap_or_default();
            let comment = review
                .get("comment")
                .and_then(Value::as_str)
                .unwrap_or_default();

            format!("**{sender}**{when}\n> {}", clipped(comment))
        })
        .collect();

    let total = answer
        .get("reviewCount")
        .and_then(Value::as_u64)
        .and_then(|count| usize::try_from(count).ok())
        .unwrap_or(written.len())
        .saturating_sub(written.len() - reviews.len());

    let shown = if reviews.len() == written.len() {
        MAX_REVIEWS
    } else {
        reviews.len().min(MAX_REVIEWS)
    };

    if total > MAX_REVIEWS {
        lines.push(format!("-# The newest {shown} of {total} reviews"));
    }

    lines.join("\n")
}

impl Plugin for ReviewDb {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn configure(&mut self, settings: &PluginSettings) {
        self.service = settings.address(SERVICE).to_owned();
        self.hide_blocked = settings.bool("hide_blocked");
        self.hide_times = settings.bool("hide_times");
    }

    fn on_message_command(
        &mut self,
        _context: HookContext<'_>,
        invocation: &MessageInvocation<'_>,
    ) -> CommandReply {
        match invocation
            .message
            .and_then(|message| message.get("author"))
            .and_then(|author| Snowflake::field(author, "id"))
        {
            Some(author) => self.fetch(author),
            None => CommandReply::text(UNAVAILABLE),
        }
    }

    fn on_chat_command(
        &mut self,
        _context: HookContext<'_>,
        invocation: &ChatInvocation<'_>,
    ) -> CommandReply {
        match invocation.guild_id {
            Some(guild) => self.fetch(guild),
            None => CommandReply::text("Run /server-reviews in a server's channel."),
        }
    }

    fn on_fetched(
        &mut self,
        context: HookContext<'_>,
        _invocation: Invocation<'_>,
        fetched: &[Fetched],
    ) -> CommandReply {
        let Some(result) = Fetched::tagged(fetched, REVIEWS_TAG).map(|fetched| &fetched.result)
        else {
            return CommandReply::text("ReviewDB was never asked.");
        };

        CommandReply::text(match result {
            Ok(response) if response.is_success() => response.json().map_or_else(
                || "ReviewDB answered with nothing to show.".to_owned(),
                |answer| {
                    let nobody = HashSet::new();
                    let blocked = if self.hide_blocked {
                        &context.session.blocked_users
                    } else {
                        &nobody
                    };

                    describe(&answer, blocked, self.hide_times)
                },
            ),
            Ok(response) => format!("ReviewDB refused the request (HTTP {}).", response.status),
            Err(error) => format!("Asking ReviewDB failed: {error}."),
        })
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use vibecord_plugin_api::{FetchResponse, FetchTarget, Session};

    use super::*;
    use crate::testing::{configured, context};

    #[test]
    fn the_author_id_goes_to_the_service() {
        let session = Session::default();
        let message = json!({ "author": { "id": "7" } });
        let mut plugin = configured(ReviewDb::default(), json!({}));

        let reply = plugin.on_message_command(
            context(&session),
            &MessageInvocation {
                command: USER_REVIEWS,
                message_id: Snowflake(1),
                channel_id: Snowflake(2),
                guild_id: None,
                message: Some(&message),
            },
        );

        assert_eq!(
            reply.fetches[0].target,
            FetchTarget::Web {
                url: "https://manti.vendicated.dev/api/reviewdb/users/7/reviews?flags=0&offset=0"
                    .into()
            }
        );
    }

    #[test]
    fn reviews_are_listed_without_the_notice() {
        let session = Session::default();
        let answer = json!({
            "reviewCount": 12,
            "reviews": [
                { "type": 3, "comment": "Be respectful.", "sender": { "username": "Warning" } },
                { "type": 0, "comment": "very\n  kind", "timestamp": 1_765_400_000, "sender": { "username": "bob" } },
            ],
        });
        let mut plugin = ReviewDb::default();

        let reply = plugin.on_fetched(
            context(&session),
            Invocation::Chat(ChatInvocation {
                command: SERVER_REVIEWS,
                channel_id: Snowflake(2),
                guild_id: Some(Snowflake(60)),
                options: &[],
            }),
            &[Fetched {
                fetch: Fetch::web(Method::GET, DEFAULT_SERVICE).tagged(REVIEWS_TAG),
                result: Ok(FetchResponse {
                    status: 200,
                    content_type: Some("application/json".into()),
                    body: serde_json::to_vec(&answer).unwrap(),
                }),
            }],
        );

        assert_eq!(
            reply.content,
            "**bob** · <t:1765400000:R>\n> very kind\n-# The newest 10 of 12 reviews"
        );
        assert_eq!(
            describe(
                &json!({ "reviews": [{ "type": 3 }] }),
                &HashSet::new(),
                false
            ),
            "No one has reviewed them on ReviewDB yet."
        );
    }

    fn answered_to(plugin: &mut ReviewDb, session: &Session) -> String {
        let answer = json!({ "reviews": [
            { "comment": "rude", "timestamp": 1_765_400_000, "sender": { "username": "eve", "discordID": "66" } },
            { "comment": "nice", "timestamp": 1_765_400_000, "sender": { "username": "bob", "discordID": "7" } },
        ] });

        plugin
            .on_fetched(
                context(session),
                Invocation::Chat(ChatInvocation {
                    command: SERVER_REVIEWS,
                    channel_id: Snowflake(2),
                    guild_id: Some(Snowflake(60)),
                    options: &[],
                }),
                &[Fetched {
                    fetch: Fetch::web(Method::GET, DEFAULT_SERVICE).tagged(REVIEWS_TAG),
                    result: Ok(FetchResponse {
                        status: 200,
                        content_type: None,
                        body: serde_json::to_vec(&answer).unwrap(),
                    }),
                }],
            )
            .content
    }

    #[test]
    fn blocked_reviewers_and_times_show_by_default_and_hide_when_asked() {
        let session = Session {
            blocked_users: HashSet::from([Snowflake(66)]),
            ..Session::default()
        };
        let mut plain = configured(ReviewDb::default(), json!({}));
        let mut hiding = configured(
            ReviewDb::default(),
            json!({ "hide_blocked": true, "hide_times": true }),
        );

        let shown = answered_to(&mut plain, &session);

        assert!(shown.contains("**eve** · <t:1765400000:R>"));
        assert_eq!(answered_to(&mut hiding, &session), "**bob**\n> nice");
    }
}
