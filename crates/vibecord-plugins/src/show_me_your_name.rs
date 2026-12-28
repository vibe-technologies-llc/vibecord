use std::collections::HashMap;

use serde_json::Value;
use vibecord_plugin_api::{
    Dispatch, DispatchFlow, HookContext, Plugin, PluginMeta, PluginSettings, RequestHead,
    RestResponse, SettingSpec, Snowflake,
};

use crate::{carriers, routes};

const USER_NICK: &str = "user-nick";
const NICK_USER: &str = "nick-user";
const USER_ONLY: &str = "user";
const TEMPLATE: &str = "template";
const FRIEND_DMS_ONLY: &str = "friend_nicknames_only_in_dms";
const PLACEHOLDERS: &[(&str, Name)] = &[
    ("{display}", Name::Display),
    ("{username}", Name::Username),
    ("{nick}", Name::Nick),
    ("{friend}", Name::Friend),
];
const OPENING: [char; 6] = ['(', '[', '<', '«', '（', '【'];
const CLOSING: [char; 6] = [')', ']', '>', '»', '）', '】'];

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
        SettingSpec::choice(
            "mode",
            "nick-user shows Nickname (username), user-nick shows username (Nickname), user shows the username alone.",
            NICK_USER,
            &[
                (NICK_USER, "Nickname (username)"),
                (USER_NICK, "Username (nickname)"),
                (USER_ONLY, "Username only"),
            ],
        ),
        SettingSpec::bool(
            "in_replies",
            "Also rename the author of the message a reply points to.",
            false,
        ),
        SettingSpec::text(
            TEMPLATE,
            "Your own order of names, with {display}, {username}, {nick} and {friend}, such as `{friend} ({username})`. Names that repeat or are missing drop out with their brackets. Empty uses the order above.",
            "",
        ),
        SettingSpec::bool(
            FRIEND_DMS_ONLY,
            "Fill {friend} only in direct messages.",
            false,
        ),
    ],
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Name {
    Display,
    Username,
    Nick,
    Friend,
}

#[derive(Debug, PartialEq, Eq)]
struct Unit {
    separator: String,
    open: String,
    name: Name,
    close: String,
}

#[derive(Debug, PartialEq, Eq)]
struct Template {
    lead: String,
    units: Vec<Unit>,
    tail: String,
}

fn next_placeholder(text: &str) -> Option<(usize, &'static str, Name)> {
    PLACEHOLDERS
        .iter()
        .filter_map(|(written, name)| Some((text.find(written)?, *written, *name)))
        .min_by_key(|(at, ..)| *at)
}

fn split_opening(literal: &str) -> (&str, &str) {
    let start = literal.trim_end_matches(OPENING).len();

    literal.split_at(start)
}

fn split_closing(literal: &str) -> (&str, &str) {
    let end = literal.len() - literal.trim_start_matches(CLOSING).len();

    literal.split_at(end)
}

impl Template {
    fn parse(text: &str) -> Option<Self> {
        let mut literals = Vec::new();
        let mut names = Vec::new();
        let mut rest = text.trim();

        while let Some((at, written, name)) = next_placeholder(rest) {
            literals.push(&rest[..at]);
            names.push(name);
            rest = &rest[at + written.len()..];
        }

        literals.push(rest);

        if names.is_empty() {
            return None;
        }

        let mut lead = String::new();
        let mut tail = String::new();
        let mut units: Vec<Unit> = Vec::new();

        for (index, literal) in literals.iter().enumerate() {
            let (close, after) = if index == 0 {
                ("", *literal)
            } else {
                split_closing(literal)
            };

            if let Some(previous) = units.last_mut() {
                previous.close = close.to_owned();
            }

            match names.get(index) {
                Some(name) => {
                    let (separator, open) = split_opening(after);

                    if index == 0 {
                        lead = separator.to_owned();
                    }

                    units.push(Unit {
                        separator: if index == 0 {
                            String::new()
                        } else {
                            separator.to_owned()
                        },
                        open: open.to_owned(),
                        name: *name,
                        close: String::new(),
                    });
                }

                None => tail = after.to_owned(),
            }
        }

        Some(Self { lead, units, tail })
    }

    fn render(&self, value: impl Fn(Name) -> Option<String>) -> Option<String> {
        let mut shown: Vec<String> = Vec::new();
        let mut output = String::new();

        for (index, unit) in self.units.iter().enumerate() {
            let Some(name) = value(unit.name).filter(|name| !name.trim().is_empty()) else {
                continue;
            };
            let folded = name.to_lowercase();

            if shown.contains(&folded) {
                continue;
            }

            if shown.is_empty() && index > 0 {
                output.push_str(&name);
            } else {
                output.push_str(&unit.separator);
                output.push_str(&unit.open);
                output.push_str(&name);
                output.push_str(&unit.close);
            }

            shown.push(folded);
        }

        (!shown.is_empty()).then(|| format!("{}{output}{}", self.lead, self.tail))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    NickUser,
    UserNick,
    UserOnly,
}

pub struct ShowMeYourName {
    mode: Mode,
    in_replies: bool,
    template: Option<Template>,
    friend_dms_only: bool,
    friends: HashMap<Snowflake, String>,
}

impl Default for ShowMeYourName {
    fn default() -> Self {
        Self {
            mode: Mode::NickUser,
            in_replies: false,
            template: None,
            friend_dms_only: false,
            friends: HashMap::new(),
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

    fn learn_relationship(&mut self, relationship: &Value) {
        let Some(user) = Snowflake::field(relationship, "id") else {
            return;
        };

        match relationship.get("nickname").and_then(Value::as_str) {
            Some(nickname) if !nickname.is_empty() => {
                self.friends.insert(user, nickname.to_owned());
            }

            _ => {
                self.friends.remove(&user);
            }
        }
    }

    fn templated(&self, template: &Template, in_server: bool, message: &mut Value) {
        let Some(author) = message.get("author") else {
            return;
        };
        let text = |value: &Value, key: &str| {
            value
                .get(key)
                .and_then(Value::as_str)
                .filter(|text| !text.is_empty())
                .map(str::to_owned)
        };

        let Some(username) = text(author, "username") else {
            return;
        };

        let display = text(author, "global_name");
        let nick = message
            .get("member")
            .and_then(|member| text(member, "nick"));
        let friend = Snowflake::field(author, "id")
            .filter(|_| !(in_server && self.friend_dms_only))
            .and_then(|id| self.friends.get(&id).cloned());

        let Some(combined) = template.render(|name| match name {
            Name::Display => Some(display.clone().unwrap_or_else(|| username.clone())),
            Name::Username => Some(username.clone()),
            Name::Nick => nick.clone(),
            Name::Friend => friend.clone(),
        }) else {
            return;
        };

        let current = nick.as_deref().or(display.as_deref()).unwrap_or(&username);

        if combined == current {
            return;
        }

        let key = if nick.is_some() {
            "nick"
        } else {
            "global_name"
        };
        let holder = if nick.is_some() { "member" } else { "author" };

        message[holder][key] = Value::String(combined);
    }

    fn rename(&self, context: HookContext<'_>, in_server: bool, message: &mut Value) {
        let Some(author) = message.get("author") else {
            return;
        };

        if author.get("bot").and_then(Value::as_bool) == Some(true)
            || Snowflake::field(author, "id").is_some_and(|id| context.session.is_self(id))
        {
            return;
        }

        if let Some(template) = &self.template {
            self.templated(template, in_server, message);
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
        let in_server = message.get("guild_id").is_some()
            || Snowflake::field(message, "channel_id")
                .is_some_and(|channel| context.session.guild_of_channel(channel).is_some());

        self.rename(context, in_server, message);

        if self.in_replies
            && let Some(referenced) = message.get_mut("referenced_message")
        {
            self.rename(context, in_server, referenced);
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
        self.template = Template::parse(settings.text(TEMPLATE));
        self.friend_dms_only = settings.bool(FRIEND_DMS_ONLY);
    }

    fn wants_dispatch(&self, name: &str) -> bool {
        matches!(
            name,
            "MESSAGE_CREATE"
                | "MESSAGE_UPDATE"
                | "READY"
                | "RELATIONSHIP_ADD"
                | "RELATIONSHIP_UPDATE"
                | "RELATIONSHIP_REMOVE"
        )
    }

    fn on_dispatch(&mut self, context: HookContext<'_>, event: &mut Dispatch) -> DispatchFlow {
        match event.name.as_str() {
            "READY" => {
                let relationships = event.data.get("relationships").and_then(Value::as_array);

                self.friends.clear();

                for relationship in relationships.into_iter().flatten() {
                    self.learn_relationship(relationship);
                }
            }

            "RELATIONSHIP_ADD" | "RELATIONSHIP_UPDATE" => self.learn_relationship(&event.data),

            "RELATIONSHIP_REMOVE" => {
                if let Some(user) = Snowflake::field(&event.data, "id") {
                    self.friends.remove(&user);
                }
            }

            _ => self.rename_message(context, &mut event.data),
        }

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
        for message in carriers::page_messages(response) {
            self.rename_message(context, message);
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

    fn templated(template: &str, extra: Value) -> ShowMeYourName {
        let mut plugin = configured(
            ShowMeYourName::default(),
            json!({ "template": template, "friend_nicknames_only_in_dms": extra }),
        );
        let mut ready = Dispatch::new(
            "READY",
            None,
            json!({ "relationships": [{ "id": "7", "type": 1, "nickname": "Pal" }] }),
        );

        plugin.on_dispatch(context(&Session::default()), &mut ready);

        plugin
    }

    #[test]
    fn a_template_orders_the_names_and_drops_missing_or_repeated_ones() {
        let session = Session::default();
        let mut plugin = templated("{friend} ({username}) [{nick}]", json!(false));

        let all = renamed(&mut plugin, &session, message(Some("Ally"), Some("Boss")));
        let repeated = renamed(&mut plugin, &session, message(Some("Ally"), Some("ALICE")));

        assert_eq!(all["member"]["nick"], json!("Pal (alice) [Boss]"));
        assert_eq!(repeated["member"]["nick"], json!("Pal (alice)"));

        let mut plain = templated("{nick} ({username})", json!(false));

        assert_eq!(
            renamed(&mut plain, &session, message(Some("Ally"), None))["author"]["global_name"],
            json!("alice")
        );
    }

    #[test]
    fn friend_nicknames_can_be_kept_to_direct_messages() {
        let session = Session::default();
        let mut everywhere = templated("{friend}", json!(false));
        let mut direct = templated("{friend}", json!(true));
        let mut in_server = message(Some("Ally"), None);

        in_server["guild_id"] = json!("100");

        assert_eq!(
            renamed(&mut everywhere, &session, in_server.clone())["author"]["global_name"],
            json!("Pal")
        );
        assert_eq!(renamed(&mut direct, &session, in_server.clone()), in_server);
        assert_eq!(
            renamed(&mut direct, &session, message(None, None))["author"]["global_name"],
            json!("Pal")
        );
    }

    #[test]
    fn an_empty_template_keeps_the_order_setting() {
        let session = Session::default();
        let mut plugin = templated("", json!(false));

        assert_eq!(
            renamed(&mut plugin, &session, message(Some("Ally"), None))["author"]["global_name"],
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
