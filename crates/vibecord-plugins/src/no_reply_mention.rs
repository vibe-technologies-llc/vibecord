use std::collections::HashSet;

use serde_json::{Value, json};
use vibecord_plugin_api::{
    Dispatch, DispatchFlow, HookContext, Plugin, PluginMeta, PluginSettings, RequestFlow,
    RequestHead, RestRequest, RestResponse, Session, SettingSpec, Snowflake,
};

use crate::{bounded::Bounded, routes, terms};

const MESSAGES_KEPT: usize = 5000;
const MEMBERS_KEPT: usize = 5000;
const PING_OTHERS: &str = "ping-others";

static META: PluginMeta = PluginMeta {
    id: "no-reply-mention",
    name: "No Reply Mention",
    description: "Turns off the reply ping by default when replying to a message.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[],
    chat_commands: &[],
    settings: &[
        SettingSpec::text(
            "except_users",
            "User ids the exceptions apply to, separated by commas.",
            "",
        ),
        SettingSpec::text(
            "except_roles",
            "Role ids the exceptions apply to, separated by commas.",
            "",
        ),
        SettingSpec::choice(
            "exceptions_mode",
            "What happens to the users and roles listed above.",
            "ping-listed",
            &[
                ("ping-listed", "Still ping these"),
                (PING_OTHERS, "Ping everyone but these"),
            ],
        ),
    ],
};

pub struct NoReplyMention {
    users: HashSet<Snowflake>,
    roles: HashSet<Snowflake>,
    ping_others: bool,
    authors: Bounded<Snowflake, Snowflake>,
    member_roles: Bounded<(Snowflake, Snowflake), Vec<Snowflake>>,
}

impl Default for NoReplyMention {
    fn default() -> Self {
        Self {
            users: HashSet::new(),
            roles: HashSet::new(),
            ping_others: false,
            authors: Bounded::new(MESSAGES_KEPT),
            member_roles: Bounded::new(MEMBERS_KEPT),
        }
    }
}

fn roles_of(member: &Value) -> Option<Vec<Snowflake>> {
    Some(
        member
            .get("roles")?
            .as_array()?
            .iter()
            .filter_map(Snowflake::from_json)
            .collect(),
    )
}

impl NoReplyMention {
    fn has_exceptions(&self) -> bool {
        !self.users.is_empty() || !self.roles.is_empty()
    }

    fn learn_member(&mut self, guild: Option<Snowflake>, user: Option<Snowflake>, member: &Value) {
        if let (Some(guild), Some(user), Some(roles)) = (guild, user, roles_of(member)) {
            self.member_roles.insert((guild, user), roles);
        }
    }

    fn learn_message(&mut self, session: &Session, message: &Value) {
        let author = message
            .get("author")
            .and_then(|author| Snowflake::field(author, "id"));

        if let (Some(id), Some(author)) = (Snowflake::field(message, "id"), author) {
            self.authors.insert(id, author);
        }

        if let Some(member) = message.get("member") {
            let guild = Snowflake::field(message, "guild_id").or_else(|| {
                Snowflake::field(message, "channel_id")
                    .and_then(|channel| session.guild_of_channel(channel))
            });

            self.learn_member(guild, author, member);
        }

        if let Some(replied) = message.get("referenced_message").filter(|m| m.is_object()) {
            self.learn_message(session, replied);
        }
    }

    fn listed(&self, author: Snowflake, guild: Option<Snowflake>) -> Option<bool> {
        if self.users.contains(&author) {
            return Some(true);
        }

        match guild {
            Some(guild) if !self.roles.is_empty() => self
                .member_roles
                .get(&(guild, author))
                .map(|roles| roles.iter().any(|role| self.roles.contains(role))),

            _ => Some(false),
        }
    }

    fn keeps_the_ping(&self, session: &Session, head: &RequestHead, reference: &Value) -> bool {
        if !self.has_exceptions() {
            return false;
        }

        let guild = routes::channel_of(head).and_then(|channel| session.guild_of_channel(channel));

        Snowflake::field(reference, "message_id")
            .and_then(|message| self.authors.get(&message).copied())
            .and_then(|author| self.listed(author, guild))
            .is_some_and(|listed| listed != self.ping_others)
    }
}

impl Plugin for NoReplyMention {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn configure(&mut self, settings: &PluginSettings) {
        self.users = terms::ids(settings.text("except_users"));
        self.roles = terms::ids(settings.text("except_roles"));
        self.ping_others = settings.text("exceptions_mode") == PING_OTHERS;

        if !self.has_exceptions() {
            self.authors.clear();
            self.member_roles.clear();
        }
    }

    fn wants_dispatch(&self, name: &str) -> bool {
        self.has_exceptions()
            && matches!(
                name,
                "MESSAGE_CREATE" | "MESSAGE_UPDATE" | "GUILD_MEMBER_UPDATE" | "GUILD_MEMBERS_CHUNK"
            )
    }

    fn on_dispatch(&mut self, context: HookContext<'_>, event: &mut Dispatch) -> DispatchFlow {
        let guild = Snowflake::field(&event.data, "guild_id");
        let user_of = |member: &Value| {
            member
                .get("user")
                .and_then(|user| Snowflake::field(user, "id"))
        };

        match event.name.as_str() {
            "GUILD_MEMBER_UPDATE" => {
                self.learn_member(guild, user_of(&event.data), &event.data);
            }

            "GUILD_MEMBERS_CHUNK" => {
                for member in event
                    .data
                    .get("members")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                {
                    self.learn_member(guild, user_of(member), member);
                }
            }

            _ => self.learn_message(context.session, &event.data),
        }

        DispatchFlow::Forward
    }

    fn wants_response(&self, head: &RequestHead) -> bool {
        self.has_exceptions() && routes::is_message_list(head)
    }

    fn on_response(
        &mut self,
        context: HookContext<'_>,
        _head: &RequestHead,
        response: &mut RestResponse,
    ) {
        if let Some(Value::Array(page)) = response.body.as_ref() {
            for message in page {
                self.learn_message(context.session, message);
            }
        }
    }

    fn wants_request(&self, head: &RequestHead) -> bool {
        routes::is_message_send(head)
    }

    fn on_request(&mut self, context: HookContext<'_>, request: &mut RestRequest) -> RequestFlow {
        let Some(body) = request.body.as_mut().and_then(Value::as_object_mut) else {
            return RequestFlow::Forward;
        };

        let Some(reference) = body.get("message_reference") else {
            return RequestFlow::Forward;
        };

        if self.keeps_the_ping(context.session, &request.head, reference) {
            return RequestFlow::Forward;
        }

        let mentions = body
            .entry("allowed_mentions")
            .or_insert_with(|| json!({ "parse": ["users", "roles", "everyone"] }));

        if let Some(mentions) = mentions.as_object_mut() {
            mentions.insert("replied_user".into(), Value::Bool(false));
        }

        RequestFlow::Forward
    }
}

#[cfg(test)]
mod tests {
    use http::Method;

    use super::*;
    use crate::testing::{configured, context, request};

    #[test]
    fn replies_stop_pinging() {
        let session = Session::default();
        let mut plain = request(
            Method::POST,
            "/api/v9/channels/1/messages",
            json!({ "content": "hi" }),
        );
        let mut reply = request(
            Method::POST,
            "/api/v9/channels/1/messages",
            json!({ "content": "hi", "message_reference": { "message_id": "2" } }),
        );
        let mut explicit = request(
            Method::POST,
            "/api/v9/channels/1/messages",
            json!({ "message_reference": { "message_id": "2" }, "allowed_mentions": { "parse": [], "replied_user": true } }),
        );

        NoReplyMention::default().on_request(context(&session), &mut plain);
        NoReplyMention::default().on_request(context(&session), &mut reply);
        NoReplyMention::default().on_request(context(&session), &mut explicit);

        assert!(plain.body.unwrap().get("allowed_mentions").is_none());
        assert_eq!(
            reply.body.unwrap()["allowed_mentions"],
            json!({ "parse": ["users", "roles", "everyone"], "replied_user": false })
        );
        assert_eq!(
            explicit.body.unwrap()["allowed_mentions"],
            json!({ "parse": [], "replied_user": false })
        );
    }

    fn replied_user(plugin: &mut NoReplyMention, session: &Session, message: &str) -> Value {
        let mut reply = request(
            Method::POST,
            "/api/v9/channels/5/messages",
            json!({ "message_reference": { "message_id": message } }),
        );

        plugin.on_request(context(session), &mut reply);

        reply.body.unwrap()["allowed_mentions"]["replied_user"].take()
    }

    fn seen(plugin: &mut NoReplyMention, session: &Session, message: Value) {
        let mut event = Dispatch::new("MESSAGE_CREATE", Some(1), message);

        plugin.on_dispatch(context(session), &mut event);
    }

    fn in_guild() -> Session {
        let mut session = Session::default();

        session.channel_guilds.insert(Snowflake(5), Snowflake(9));
        session
    }

    fn written(id: &str, author: &str, roles: Value) -> Value {
        json!({
            "id": id,
            "channel_id": "5",
            "guild_id": "9",
            "author": { "id": author },
            "member": { "roles": roles },
        })
    }

    #[test]
    fn listed_users_and_roles_are_still_pinged_and_unknown_authors_are_not() {
        let session = in_guild();
        let mut plugin = configured(
            NoReplyMention::default(),
            json!({ "except_users": "20", "except_roles": "700" }),
        );

        seen(&mut plugin, &session, written("1", "20", json!([])));
        seen(&mut plugin, &session, written("2", "21", json!(["700"])));
        seen(&mut plugin, &session, written("3", "22", json!(["701"])));

        assert_eq!(replied_user(&mut plugin, &session, "1"), Value::Null);
        assert_eq!(replied_user(&mut plugin, &session, "2"), Value::Null);
        assert_eq!(replied_user(&mut plugin, &session, "3"), json!(false));
        assert_eq!(replied_user(&mut plugin, &session, "99"), json!(false));
    }

    #[test]
    fn the_other_mode_pings_everyone_but_the_listed() {
        let session = in_guild();
        let mut plugin = configured(
            NoReplyMention::default(),
            json!({ "except_users": "20", "exceptions_mode": "ping-others" }),
        );
        let mut page = RestResponse {
            status: 200,
            body: Some(json!([
                { "id": "1", "author": { "id": "20" } },
                { "id": "2", "author": { "id": "21" } },
            ])),
        };
        let listing = crate::testing::head(Method::GET, "/api/v9/channels/5/messages");

        assert!(plugin.wants_response(&listing));

        plugin.on_response(context(&session), &listing, &mut page);

        assert_eq!(replied_user(&mut plugin, &session, "1"), json!(false));
        assert_eq!(replied_user(&mut plugin, &session, "2"), Value::Null);
        assert_eq!(replied_user(&mut plugin, &session, "99"), json!(false));
    }

    #[test]
    fn without_exceptions_nothing_is_watched_and_every_reply_is_quiet() {
        let session = in_guild();
        let mut plugin = configured(NoReplyMention::default(), json!({}));

        seen(&mut plugin, &session, written("1", "20", json!([])));

        assert!(!plugin.wants_dispatch("MESSAGE_CREATE"));
        assert_eq!(replied_user(&mut plugin, &session, "1"), json!(false));
    }
}
