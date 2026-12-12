use serde_json::Value;
use vibecord_plugin_api::{
    Dispatch, DispatchFlow, HookContext, Plugin, PluginMeta, PluginSettings, RequestHead,
    RestResponse, SettingKind, SettingSpec, Snowflake,
};

use crate::{bounded::Bounded, routes};

const LOWERCASE: &str = "lowercase";
const CAPITALIZED: &str = "capitalized";
const REMEMBERED: usize = 5000;
const MAX_PRONOUNS_CHARS: usize = 40;

static META: PluginMeta = PluginMeta {
    id: "user-messages-pronouns",
    name: "User Messages Pronouns",
    description: "Shows people's pronouns next to their name on their messages, once Discord \
                  has shown you their profile. Discord keeps names it learns, so the pronouns \
                  may show elsewhere too.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[],
    chat_commands: &[],
    settings: &[
        SettingSpec {
            key: "format",
            description: "lowercase shows they/them, capitalized shows They/Them.",
            kind: SettingKind::Choice {
                default: LOWERCASE,
                options: &[LOWERCASE, CAPITALIZED],
            },
        },
        SettingSpec {
            key: "show_self",
            description: "Also show your own pronouns on your messages.",
            kind: SettingKind::Bool { default: false },
        },
    ],
};

pub struct UserMessagesPronouns {
    pronouns: Bounded<Snowflake, String>,
    capitalized: bool,
    show_self: bool,
}

impl Default for UserMessagesPronouns {
    fn default() -> Self {
        Self {
            pronouns: Bounded::new(REMEMBERED),
            capitalized: false,
            show_self: false,
        }
    }
}

fn capitalize(pronouns: &str) -> String {
    let mut start = true;

    pronouns
        .chars()
        .map(|character| {
            let shown = if start {
                character.to_uppercase().next().unwrap_or(character)
            } else {
                character
            };

            start = !character.is_alphanumeric();

            shown
        })
        .collect()
}

fn profile_pronouns(profile: &Value) -> Option<(Snowflake, String)> {
    let user = Snowflake::field(profile.get("user")?, "id")?;
    let pronouns = profile
        .get("user_profile")
        .and_then(|section| section.get("pronouns"))
        .and_then(Value::as_str)
        .unwrap_or_default();

    let pronouns: String = pronouns.trim().chars().take(MAX_PRONOUNS_CHARS).collect();

    Some((user, pronouns))
}

impl UserMessagesPronouns {
    fn shown(&self, pronouns: &str) -> String {
        if self.capitalized {
            capitalize(pronouns)
        } else {
            pronouns.to_lowercase()
        }
    }

    fn mark(&self, context: HookContext<'_>, message: &mut Value) {
        let Some(author) = message.get("author") else {
            return;
        };
        let Some(id) = Snowflake::field(author, "id") else {
            return;
        };

        if author.get("bot").and_then(Value::as_bool) == Some(true)
            || (!self.show_self && context.session.is_self(id))
        {
            return;
        }

        let Some(pronouns) = self.pronouns.get(&id) else {
            return;
        };
        let suffix = format!(" ({})", self.shown(pronouns));

        let username = author
            .get("username")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();

        let nick = message
            .get_mut("member")
            .and_then(|member| member.get_mut("nick"))
            .filter(|nick| nick.as_str().is_some_and(|nick| !nick.is_empty()));

        let target = match nick {
            Some(nick) => nick,
            None => {
                let Some(author) = message.get_mut("author").and_then(Value::as_object_mut) else {
                    return;
                };

                let name = author
                    .entry("global_name")
                    .or_insert_with(|| Value::String(username.clone()));

                if !name.as_str().is_some_and(|name| !name.is_empty()) {
                    *name = Value::String(username);
                }

                name
            }
        };

        if let Some(shown) = target.as_str()
            && !shown.ends_with(&suffix)
        {
            *target = Value::String(format!("{shown}{suffix}"));
        }
    }

    fn mark_message(&self, context: HookContext<'_>, message: &mut Value) {
        self.mark(context, message);

        if let Some(referenced) = message.get_mut("referenced_message") {
            self.mark(context, referenced);
        }
    }
}

impl Plugin for UserMessagesPronouns {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn configure(&mut self, settings: &PluginSettings) {
        self.capitalized = settings.text("format") == CAPITALIZED;
        self.show_self = settings.bool("show_self");
    }

    fn wants_dispatch(&self, name: &str) -> bool {
        matches!(name, "MESSAGE_CREATE" | "MESSAGE_UPDATE")
    }

    fn on_dispatch(&mut self, context: HookContext<'_>, event: &mut Dispatch) -> DispatchFlow {
        self.mark_message(context, &mut event.data);

        DispatchFlow::Forward
    }

    fn wants_response(&self, head: &RequestHead) -> bool {
        routes::is_message_list(head) || routes::is_profile(head)
    }

    fn on_response(
        &mut self,
        context: HookContext<'_>,
        head: &RequestHead,
        response: &mut RestResponse,
    ) {
        if routes::is_profile(head) {
            if let Some((user, pronouns)) = response.body.as_ref().and_then(profile_pronouns) {
                if pronouns.is_empty() {
                    self.pronouns.remove(&user);
                } else {
                    self.pronouns.insert(user, pronouns);
                }
            }

            return;
        }

        if let Some(Value::Array(page)) = response.body.as_mut() {
            for message in page {
                self.mark_message(context, message);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use http::Method;
    use serde_json::json;
    use vibecord_plugin_api::Session;

    use super::*;
    use crate::testing::{configured, context, head};

    fn learn(plugin: &mut UserMessagesPronouns, session: &Session, id: &str, pronouns: &str) {
        let mut response = RestResponse {
            status: 200,
            body: Some(json!({
                "user": { "id": id, "username": "someone" },
                "user_profile": { "pronouns": pronouns },
            })),
        };

        plugin.on_response(
            context(session),
            &head(Method::GET, &format!("/api/v9/users/{id}/profile")),
            &mut response,
        );
    }

    fn marked(plugin: &mut UserMessagesPronouns, session: &Session, data: Value) -> Value {
        let mut event = Dispatch::new("MESSAGE_CREATE", Some(1), data);

        plugin.on_dispatch(context(session), &mut event);

        event.data
    }

    #[test]
    fn names_carry_the_pronouns_their_profile_showed_once() {
        let session = Session::default();
        let mut plugin = configured(UserMessagesPronouns::default(), json!({}));

        learn(&mut plugin, &session, "7", "She/Her");

        let shown = marked(
            &mut plugin,
            &session,
            json!({ "author": { "id": "7", "username": "alice", "global_name": "Ally" } }),
        );
        let nicked = marked(
            &mut plugin,
            &session,
            json!({
                "author": { "id": "7", "username": "alice", "global_name": "Ally" },
                "member": { "nick": "Boss" },
            }),
        );
        let bare = marked(
            &mut plugin,
            &session,
            json!({ "author": { "id": "7", "username": "alice", "global_name": null } }),
        );
        let twice = marked(&mut plugin, &session, shown.clone());

        assert_eq!(shown["author"]["global_name"], "Ally (she/her)");
        assert_eq!(nicked["member"]["nick"], "Boss (she/her)");
        assert_eq!(nicked["author"]["global_name"], "Ally");
        assert_eq!(bare["author"]["global_name"], "alice (she/her)");
        assert_eq!(twice, shown);
    }

    #[test]
    fn unknown_people_bots_and_cleared_pronouns_are_left_alone() {
        let session = Session::default();
        let mut plugin = configured(UserMessagesPronouns::default(), json!({}));
        let message =
            json!({ "author": { "id": "7", "username": "alice", "global_name": "Ally" } });
        let bot = json!({ "author": { "id": "8", "username": "hook", "bot": true } });

        assert_eq!(marked(&mut plugin, &session, message.clone()), message);

        learn(&mut plugin, &session, "8", "it/its");
        learn(&mut plugin, &session, "7", "they/them");
        learn(&mut plugin, &session, "7", "  ");

        assert_eq!(marked(&mut plugin, &session, message.clone()), message);
        assert_eq!(marked(&mut plugin, &session, bot.clone()), bot);
    }

    #[test]
    fn capitalized_format_and_replies_and_pages() {
        let session = Session::default();
        let mut plugin = configured(
            UserMessagesPronouns::default(),
            json!({ "format": "capitalized" }),
        );

        learn(&mut plugin, &session, "7", "they/them");

        let mut page = RestResponse {
            status: 200,
            body: Some(json!([{
                "author": { "id": "9", "username": "bob", "global_name": "Bob" },
                "referenced_message": {
                    "author": { "id": "7", "username": "alice", "global_name": "Ally" },
                },
            }])),
        };

        plugin.on_response(
            context(&session),
            &head(Method::GET, "/api/v9/channels/1/messages?limit=50"),
            &mut page,
        );

        let body = page.body.unwrap();

        assert_eq!(body[0]["author"]["global_name"], "Bob");
        assert_eq!(
            body[0]["referenced_message"]["author"]["global_name"],
            "Ally (They/Them)"
        );
    }
}
