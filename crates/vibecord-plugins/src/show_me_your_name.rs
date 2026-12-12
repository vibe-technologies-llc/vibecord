use serde_json::Value;
use vibecord_plugin_api::{
    Dispatch, DispatchFlow, HookContext, Plugin, PluginMeta, PluginSettings, RequestHead,
    RestResponse, SettingKind, SettingSpec, Snowflake,
};

use crate::routes;

const USER_NICK: &str = "user-nick";
const NICK_USER: &str = "nick-user";
const USER_ONLY: &str = "user";

static META: PluginMeta = PluginMeta {
    id: "show-me-your-name",
    name: "Show Me Your Name",
    description: "Shows people's usernames next to their nicknames and display names on their messages. Discord keeps names it learns, so the pair may show elsewhere too.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[],
    chat_commands: &[],
    settings: &[
        SettingSpec {
            key: "mode",
            description: "nick-user shows Nickname (username), user-nick shows username (Nickname), user shows the username alone.",
            kind: SettingKind::Choice {
                default: NICK_USER,
                options: &[NICK_USER, USER_NICK, USER_ONLY],
            },
        },
        SettingSpec {
            key: "in_replies",
            description: "Also rename the author of the message a reply points to.",
            kind: SettingKind::Bool { default: false },
        },
    ],
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    NickUser,
    UserNick,
    UserOnly,
}

pub struct ShowMeYourName {
    mode: Mode,
    in_replies: bool,
}

impl Default for ShowMeYourName {
    fn default() -> Self {
        Self {
            mode: Mode::NickUser,
            in_replies: false,
        }
    }
}

impl ShowMeYourName {
    fn combined(&self, shown: &str, username: &str) -> Option<String> {
        if shown.trim().is_empty() || shown.eq_ignore_ascii_case(username) {
            return None;
        }

        Some(match self.mode {
            Mode::NickUser => format!("{shown} ({username})"),
            Mode::UserNick => format!("{username} ({shown})"),
            Mode::UserOnly => username.to_owned(),
        })
    }

    fn rename(&self, context: HookContext<'_>, message: &mut Value) {
        let Some(author) = message.get("author") else {
            return;
        };

        if author.get("bot").and_then(Value::as_bool) == Some(true)
            || Snowflake::field(author, "id").is_some_and(|id| context.session.is_self(id))
        {
            return;
        }

        let Some(username) = author
            .get("username")
            .and_then(Value::as_str)
            .map(str::to_owned)
        else {
            return;
        };

        let nick = message
            .get_mut("member")
            .and_then(|member| member.get_mut("nick"))
            .filter(|nick| nick.as_str().is_some_and(|nick| !nick.is_empty()));

        let target = match nick {
            Some(nick) => Some(nick),
            None => message
                .get_mut("author")
                .and_then(|author| author.get_mut("global_name"))
                .filter(|name| name.is_string()),
        };

        if let Some(target) = target
            && let Some(combined) = target
                .as_str()
                .and_then(|shown| self.combined(shown, &username))
        {
            *target = Value::String(combined);
        }
    }

    fn rename_message(&self, context: HookContext<'_>, message: &mut Value) {
        self.rename(context, message);

        if self.in_replies
            && let Some(referenced) = message.get_mut("referenced_message")
        {
            self.rename(context, referenced);
        }
    }
}

impl Plugin for ShowMeYourName {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn configure(&mut self, settings: &PluginSettings) {
        self.mode = match settings.text("mode") {
            USER_NICK => Mode::UserNick,
            USER_ONLY => Mode::UserOnly,
            _ => Mode::NickUser,
        };
        self.in_replies = settings.bool("in_replies");
    }

    fn wants_dispatch(&self, name: &str) -> bool {
        matches!(name, "MESSAGE_CREATE" | "MESSAGE_UPDATE")
    }

    fn on_dispatch(&mut self, context: HookContext<'_>, event: &mut Dispatch) -> DispatchFlow {
        self.rename_message(context, &mut event.data);

        DispatchFlow::Forward
    }

    fn wants_response(&self, head: &RequestHead) -> bool {
        routes::is_message_list(head)
    }

    fn on_response(
        &mut self,
        context: HookContext<'_>,
        _head: &RequestHead,
        response: &mut RestResponse,
    ) {
        if let Some(Value::Array(page)) = response.body.as_mut() {
            for message in page {
                self.rename_message(context, message);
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

    fn renamed(plugin: &mut ShowMeYourName, session: &Session, data: Value) -> Value {
        let mut event = Dispatch::new("MESSAGE_CREATE", Some(1), data);

        plugin.on_dispatch(context(session), &mut event);

        event.data
    }

    fn message(global_name: Option<&str>, nick: Option<&str>) -> Value {
        let mut message = json!({
            "author": { "id": "7", "username": "alice", "global_name": global_name },
        });

        if let Some(nick) = nick {
            message["member"] = json!({ "nick": nick });
        }

        message
    }

    #[test]
    fn nicknames_and_display_names_carry_the_username() {
        let session = Session::default();
        let mut plugin = configured(ShowMeYourName::default(), json!({}));

        let nicked = renamed(&mut plugin, &session, message(Some("Ally"), Some("Boss")));
        let displayed = renamed(&mut plugin, &session, message(Some("Ally"), None));

        assert_eq!(nicked["member"]["nick"], json!("Boss (alice)"));
        assert_eq!(nicked["author"]["global_name"], json!("Ally"));
        assert_eq!(displayed["author"]["global_name"], json!("Ally (alice)"));
        assert_eq!(
            renamed(&mut plugin, &session, message(Some("ALICE"), None)),
            message(Some("ALICE"), None)
        );
        assert_eq!(
            renamed(&mut plugin, &session, message(None, None)),
            message(None, None)
        );
    }

    #[test]
    fn modes_order_the_names() {
        let session = Session::default();
        let mut first = configured(ShowMeYourName::default(), json!({ "mode": "user-nick" }));
        let mut only = configured(ShowMeYourName::default(), json!({ "mode": "user" }));

        assert_eq!(
            renamed(&mut first, &session, message(Some("Ally"), None))["author"]["global_name"],
            json!("alice (Ally)")
        );
        assert_eq!(
            renamed(&mut only, &session, message(None, Some("Boss")))["member"]["nick"],
            json!("alice")
        );
    }

    #[test]
    fn own_messages_bots_and_replies_stay_unless_asked() {
        let own = Session {
            user_id: Some(Snowflake(7)),
            ..Session::default()
        };
        let session = Session::default();
        let mut plugin = configured(ShowMeYourName::default(), json!({}));
        let mut bot = message(Some("Helper"), None);
        let mut reply = message(None, None);

        bot["author"]["bot"] = json!(true);
        reply["referenced_message"] = message(Some("Ally"), None);

        assert_eq!(
            renamed(&mut plugin, &own, message(Some("Ally"), None)),
            message(Some("Ally"), None)
        );
        assert_eq!(renamed(&mut plugin, &session, bot.clone()), bot);
        assert_eq!(
            renamed(&mut plugin, &session, reply.clone())["referenced_message"]["author"]["global_name"],
            json!("Ally")
        );

        let mut replies = configured(ShowMeYourName::default(), json!({ "in_replies": true }));

        assert_eq!(
            renamed(&mut replies, &session, reply)["referenced_message"]["author"]["global_name"],
            json!("Ally (alice)")
        );
    }

    #[test]
    fn loaded_pages_are_renamed() {
        let session = Session::default();
        let listing = head(Method::GET, "/api/v9/channels/5/messages");
        let mut plugin = configured(ShowMeYourName::default(), json!({}));
        let mut response = RestResponse {
            status: 200,
            body: Some(json!([message(Some("Ally"), None)])),
        };

        assert!(plugin.wants_response(&listing));

        plugin.on_response(context(&session), &listing, &mut response);

        assert_eq!(
            response.body.unwrap()[0]["author"]["global_name"],
            json!("Ally (alice)")
        );
    }
}
