use http::Method;
use serde_json::Value;
use vibecord_plugin_api::{
    CommandReply, Dispatch, DispatchFlow, Fetch, Fetched, HookContext, Invocation, MessageCommand,
    MessageInvocation, Plugin, PluginMeta, Snowflake,
};

use crate::{bounded::Bounded, target};

const STATUS_LINKS: &str = "Status Links";
const PRESENCE: &str = "PRESENCE_UPDATE";
const MAX_USERS: usize = 5000;
const MAX_ACTIVITIES: usize = 8;

static META: PluginMeta = PluginMeta {
    id: "copy-status-urls",
    name: "Copy Status URLs",
    description: "Adds Status Links to the Apps menu: the links behind the buttons of the message author's activity.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[MessageCommand {
        name: STATUS_LINKS,
        description: "Lists the links of the author's activity buttons.",
        icon: None,
    }],
    chat_commands: &[],
    settings: &[],
};

#[derive(Clone, Debug, PartialEq, Eq)]
struct Activity {
    name: String,
    labels: Vec<String>,
    urls: Vec<String>,
    application: Option<Snowflake>,
    session: Option<String>,
}

pub struct CopyStatusUrls {
    seen: Bounded<Snowflake, Vec<Activity>>,
}

impl Default for CopyStatusUrls {
    fn default() -> Self {
        Self {
            seen: Bounded::new(MAX_USERS),
        }
    }
}

fn texts(value: Option<&Value>) -> Vec<String> {
    value
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect()
}

fn read_activity(activity: &Value) -> Option<Activity> {
    let labels = texts(activity.get("buttons"));

    if labels.is_empty() {
        return None;
    }

    let urls = match texts(activity.get("button_urls")) {
        direct if !direct.is_empty() => direct,
        _ => texts(
            activity
                .get("metadata")
                .and_then(|metadata| metadata.get("button_urls")),
        ),
    };
    let session = activity
        .get("session_id")
        .and_then(Value::as_str)
        .filter(|session| {
            !session.is_empty() && session.bytes().all(|byte| byte.is_ascii_alphanumeric())
        })
        .map(str::to_owned);

    Some(Activity {
        name: activity
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("Activity")
            .to_owned(),
        labels,
        urls,
        application: Snowflake::field(activity, "application_id"),
        session,
    })
}

fn metadata_route(user: Snowflake, activity: &Activity) -> Option<String> {
    let session = activity.session.as_ref()?;
    let application = activity.application?;

    Some(format!(
        "/users/{user}/sessions/{session}/activities/{application}/metadata"
    ))
}

fn plain(text: &str) -> String {
    text.replace(['[', ']', '`', '*'], "")
}

fn link_line(label: &str, url: &str) -> String {
    let safe = (url.starts_with("https://") || url.starts_with("http://"))
        && !url.contains(['>', ' ', '\n']);

    if safe {
        format!("{}: <{url}>", plain(label))
    } else {
        format!("{}: not a web link", plain(label))
    }
}

fn describe(user: Snowflake, activities: &[Activity]) -> String {
    let mut lines = vec![format!("**Status links of <@{user}>**")];

    for activity in activities {
        lines.push(format!("**{}**", plain(&activity.name)));

        if activity.urls.is_empty() {
            lines.push("Discord did not send the links of these buttons.".to_owned());
            continue;
        }

        lines.extend(
            activity
                .labels
                .iter()
                .zip(&activity.urls)
                .map(|(label, url)| link_line(label, url)),
        );
    }

    lines.join("\n")
}

impl CopyStatusUrls {
    fn nothing(user: Snowflake) -> CommandReply {
        CommandReply::text(format!(
            "No activity with buttons has been seen from <@{user}> since Discord started."
        ))
    }
}

impl Plugin for CopyStatusUrls {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn wants_dispatch(&self, name: &str) -> bool {
        name == PRESENCE
    }

    fn on_dispatch(&mut self, _context: HookContext<'_>, event: &mut Dispatch) -> DispatchFlow {
        let user = event
            .data
            .get("user")
            .and_then(|user| Snowflake::field(user, "id"));
        let activities = event.data.get("activities").and_then(Value::as_array);

        if let (Some(user), Some(activities)) = (user, activities) {
            let buttoned: Vec<Activity> = activities
                .iter()
                .filter_map(read_activity)
                .take(MAX_ACTIVITIES)
                .collect();

            if buttoned.is_empty() {
                self.seen.remove(&user);
            } else {
                self.seen.insert(user, buttoned);
            }
        }

        DispatchFlow::Forward
    }

    fn on_message_command(
        &mut self,
        _context: HookContext<'_>,
        invocation: &MessageInvocation<'_>,
    ) -> CommandReply {
        let Some(user) = target::author_of(invocation) else {
            return CommandReply::text(target::UNAVAILABLE);
        };
        let Some(activities) = self.seen.get(&user) else {
            return Self::nothing(user);
        };

        let fetches: Vec<Fetch> = activities
            .iter()
            .enumerate()
            .filter(|(_, activity)| activity.urls.is_empty())
            .filter_map(|(position, activity)| {
                metadata_route(user, activity)
                    .map(|route| Fetch::discord(Method::GET, route).tagged(position.to_string()))
            })
            .collect();

        if fetches.is_empty() {
            return CommandReply::text(describe(user, activities));
        }

        CommandReply::fetching(fetches)
    }

    fn on_fetched(
        &mut self,
        _context: HookContext<'_>,
        invocation: Invocation<'_>,
        fetched: &[Fetched],
    ) -> CommandReply {
        let user = match invocation {
            Invocation::Message(invocation) => target::author_of(&invocation),
            Invocation::Chat(_) => None,
        };
        let Some(user) = user else {
            return CommandReply::text(target::UNAVAILABLE);
        };
        let Some(mut activities) = self.seen.get(&user).cloned() else {
            return Self::nothing(user);
        };

        for (position, activity) in activities.iter_mut().enumerate() {
            let found = Fetched::tagged(fetched, &position.to_string())
                .filter(|answer| {
                    metadata_route(user, activity).is_some_and(|route| {
                        answer.fetch.target == Fetch::discord(Method::GET, route).target
                    })
                })
                .and_then(Fetched::success_json);

            if let Some(metadata) = found {
                activity.urls = texts(metadata.get("button_urls"));
            }
        }

        CommandReply::text(describe(user, &activities))
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use vibecord_plugin_api::{FetchResponse, FetchTarget, Session};

    use super::*;
    use crate::testing::context;

    fn presence(plugin: &mut CopyStatusUrls, activities: Value) {
        let session = Session::default();
        let mut event = Dispatch::new(
            PRESENCE,
            Some(1),
            json!({ "user": { "id": "7" }, "activities": activities }),
        );

        plugin.on_dispatch(context(&session), &mut event);
    }

    fn message() -> Value {
        json!({ "author": { "id": "7" } })
    }

    fn invocation(message: &Value) -> MessageInvocation<'_> {
        MessageInvocation {
            command: STATUS_LINKS,
            message_id: Snowflake(9),
            channel_id: Snowflake(5),
            guild_id: None,
            message: Some(message),
        }
    }

    fn ask(plugin: &mut CopyStatusUrls) -> CommandReply {
        let session = Session::default();
        let message = message();

        plugin.on_message_command(context(&session), &invocation(&message))
    }

    #[test]
    fn links_sent_with_the_presence_are_answered_at_once() {
        let mut plugin = CopyStatusUrls::default();

        presence(
            &mut plugin,
            json!([
                { "name": "Plain" },
                {
                    "name": "Game",
                    "buttons": ["Watch", "Join"],
                    "metadata": { "button_urls": ["https://a.example", "javascript:x"] },
                },
            ]),
        );

        let reply = ask(&mut plugin);

        assert!(reply.fetches.is_empty());
        assert_eq!(
            reply.content,
            "**Status links of <@7>**\n**Game**\nWatch: <https://a.example>\nJoin: not a web link"
        );
    }

    #[test]
    fn missing_links_are_asked_of_the_metadata_route() {
        let session = Session::default();
        let message = message();
        let mut plugin = CopyStatusUrls::default();

        presence(
            &mut plugin,
            json!([{ "name": "Game", "buttons": ["Watch"], "application_id": "3", "session_id": "abc" }]),
        );

        let reply = ask(&mut plugin);

        assert_eq!(
            reply.fetches[0].target,
            FetchTarget::Discord {
                route: "/users/7/sessions/abc/activities/3/metadata".into()
            }
        );

        let answer = |status, body: Value| Fetched {
            fetch: reply.fetches[0].clone(),
            result: Ok(FetchResponse {
                status,
                content_type: None,
                body: body.to_string().into_bytes(),
            }),
        };
        let found = plugin.on_fetched(
            context(&session),
            Invocation::Message(invocation(&message)),
            &[answer(200, json!({ "button_urls": ["https://b.example"] }))],
        );
        let refused = plugin.on_fetched(
            context(&session),
            Invocation::Message(invocation(&message)),
            &[answer(404, json!({}))],
        );

        assert!(found.content.ends_with("Watch: <https://b.example>"));
        assert!(
            refused
                .content
                .ends_with("Discord did not send the links of these buttons.")
        );
    }

    #[test]
    fn users_without_buttons_and_malformed_presences_say_so() {
        let mut plugin = CopyStatusUrls::default();

        presence(&mut plugin, json!([{ "name": "Game", "buttons": ["A"] }]));
        presence(&mut plugin, json!([{ "name": "Game" }]));
        presence(&mut plugin, json!("nope"));

        assert!(
            ask(&mut plugin)
                .content
                .starts_with("No activity with buttons")
        );
    }
}
