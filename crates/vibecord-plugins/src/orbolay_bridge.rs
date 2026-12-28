use std::{
    collections::{BTreeMap, HashMap},
    mem,
};

use serde_json::{Value, json};
use vibecord_plugin_api::{
    Dispatch, DispatchFlow, Effect, GatewayCommand, HookContext, Opcode, Plugin, PluginMeta,
    PluginSettings, SendFlow, SettingSpec, Snowflake, SocketEvent, SocketRequest, Timestamp,
};

use crate::{
    bounded::Bounded,
    voice_rooms::{self, VoiceRooms},
};

const PORT: &str = "port";
const DEFAULT_PORT: i64 = 6888;
const READY: &str = "READY";
const CREATE: &str = "MESSAGE_CREATE";
const RETRY_MILLIS: u64 = 5000;
const RETRY_LOST_MILLIS: i64 = 2 * RETRY_MILLIS as i64;
const CONNECT_LOST_MILLIS: i64 = 30_000;
const EPHEMERAL: u64 = 1 << 6;
const PEOPLE_KEPT: usize = 20_000;
const NAMES_KEPT: usize = 5_000;

const WATCHED: &[&str] = &[
    CREATE,
    "USER_UPDATE",
    "GUILD_UPDATE",
    "GUILD_MEMBER_ADD",
    "GUILD_MEMBER_UPDATE",
    "GUILD_MEMBERS_CHUNK",
    "CHANNEL_CREATE",
    "CHANNEL_UPDATE",
    "RELATIONSHIP_ADD",
    "RELATIONSHIP_UPDATE",
    "RELATIONSHIP_REMOVE",
];

static META: PluginMeta = PluginMeta {
    id: "orbolay-bridge",
    name: "Orbolay Bridge",
    description: "Tells the Orbolay overlay running on this computer who is in your voice call, \
                  and shows it the call's chat when it asks. Orbolay will not show who is \
                  speaking.",
    authors: &["vibecord", "Equicord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[],
    chat_commands: &[],
    settings: &[SettingSpec::integer(
        PORT,
        "Port Orbolay listens on.",
        DEFAULT_PORT,
        1,
        u16::MAX as i64,
    )],
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Link {
    #[default]
    Closed,
    Connecting {
        since: Timestamp,
    },
    Open,
}

struct Person {
    username: String,
    global_name: Option<String>,
    avatar: Option<String>,
}

pub struct OrbolayBridge {
    port: u16,
    link: Link,
    retry_since: Option<Timestamp>,
    greeted: bool,
    chat: bool,
    shown: Option<Snowflake>,
    sent: BTreeMap<Snowflake, Value>,
    rooms: VoiceRooms,
    people: Bounded<Snowflake, Person>,
    nicks: Bounded<(Snowflake, Snowflake), String>,
    friend_nicks: HashMap<Snowflake, String>,
    channel_names: Bounded<Snowflake, String>,
    guild_names: Bounded<Snowflake, String>,
    effects: Vec<Effect>,
}

impl Default for OrbolayBridge {
    fn default() -> Self {
        Self {
            port: DEFAULT_PORT as u16,
            link: Link::Closed,
            retry_since: None,
            greeted: false,
            chat: false,
            shown: None,
            sent: BTreeMap::new(),
            rooms: VoiceRooms::default(),
            people: Bounded::new(PEOPLE_KEPT),
            nicks: Bounded::new(PEOPLE_KEPT),
            friend_nicks: HashMap::new(),
            channel_names: Bounded::new(NAMES_KEPT),
            guild_names: Bounded::new(NAMES_KEPT),
            effects: Vec::new(),
        }
    }
}

fn items<'a>(value: &'a Value, key: &str) -> impl Iterator<Item = &'a Value> {
    value
        .get(key)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
}

fn text<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value
        .get(key)
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
}

fn within(since: Timestamp, now: Timestamp, millis: i64) -> bool {
    (0..millis).contains(&(now.unix_millis - since.unix_millis))
}

impl OrbolayBridge {
    fn learn_user(&mut self, user: &Value) {
        if let Some(id) = Snowflake::field(user, "id")
            && let Some(username) = text(user, "username")
        {
            self.people.insert(
                id,
                Person {
                    username: username.to_owned(),
                    global_name: text(user, "global_name").map(str::to_owned),
                    avatar: text(user, "avatar").map(str::to_owned),
                },
            );
        }
    }

    fn learn_member(&mut self, guild: Option<Snowflake>, member: &Value) {
        let user = member.get("user");

        if let Some(user) = user {
            self.learn_user(user);
        }

        if let Some(guild) = guild
            && let Some(id) = user
                .and_then(|user| Snowflake::field(user, "id"))
                .or_else(|| Snowflake::field(member, "user_id"))
            && member.get("nick").is_some()
        {
            let nick = text(member, "nick").unwrap_or_default().to_owned();

            self.nicks.insert((guild, id), nick);
        }
    }

    fn learn_channel(&mut self, channel: &Value) {
        if let Some(id) = Snowflake::field(channel, "id")
            && let Some(name) = text(channel, "name")
        {
            self.channel_names.insert(id, name.to_owned());
        }

        for user in items(channel, "recipients") {
            self.learn_user(user);
        }
    }

    fn learn_guild(&mut self, guild: &Value) {
        let id = Snowflake::field(guild, "id");

        if let Some(id) = id
            && let Some(name) = text(guild, "name")
                .or_else(|| guild.get("properties").and_then(|own| text(own, "name")))
        {
            self.guild_names.insert(id, name.to_owned());
        }

        for member in items(guild, "members") {
            self.learn_member(id, member);
        }

        for channel in items(guild, "channels") {
            self.learn_channel(channel);
        }
    }

    fn learn_merged_members(&mut self, data: &Value) {
        for (guild, members) in items(data, "guilds").zip(items(data, "merged_members")) {
            let guild = Snowflake::field(guild, "id");

            for member in members.as_array().into_iter().flatten() {
                self.learn_member(guild, member);
            }
        }
    }

    fn learn_relationship(&mut self, relationship: &Value) {
        if let Some(user) = relationship.get("user") {
            self.learn_user(user);
        }

        if let Some(id) = Snowflake::field(relationship, "id") {
            match text(relationship, "nickname") {
                Some(nickname) => self.friend_nicks.insert(id, nickname.to_owned()),
                None => self.friend_nicks.remove(&id),
            };
        }
    }

    fn learn(&mut self, event: &Dispatch) {
        let data = &event.data;
        let guild = Snowflake::field(data, "guild_id");

        match event.name.as_str() {
            READY => {
                self.friend_nicks.clear();

                if let Some(user) = data.get("user") {
                    self.learn_user(user);
                }

                for user in items(data, "users") {
                    self.learn_user(user);
                }

                for relationship in items(data, "relationships") {
                    self.learn_relationship(relationship);
                }

                for channel in items(data, "private_channels") {
                    self.learn_channel(channel);
                }

                for guild in items(data, "guilds") {
                    self.learn_guild(guild);
                }

                self.learn_merged_members(data);
            }

            "READY_SUPPLEMENTAL" => self.learn_merged_members(data),
            "GUILD_CREATE" | "GUILD_UPDATE" => self.learn_guild(data),
            "CHANNEL_CREATE" | "CHANNEL_UPDATE" => self.learn_channel(data),
            "USER_UPDATE" => self.learn_user(data),
            "GUILD_MEMBER_ADD" | "GUILD_MEMBER_UPDATE" => self.learn_member(guild, data),

            "GUILD_MEMBERS_CHUNK" => {
                for member in items(data, "members") {
                    self.learn_member(guild, member);
                }
            }

            "CALL_CREATE" | "VOICE_STATE_UPDATE" => {
                if let Some(member) = data.get("member") {
                    self.learn_member(guild, member);
                }
            }

            CREATE => {
                if let Some(author) = data.get("author") {
                    self.learn_user(author);
                }
            }

            "RELATIONSHIP_ADD" | "RELATIONSHIP_UPDATE" => self.learn_relationship(data),

            "RELATIONSHIP_REMOVE" => {
                if let Some(id) = Snowflake::field(data, "id") {
                    self.friend_nicks.remove(&id);
                }
            }

            _ => {}
        }
    }

    fn name(&self, guild: Option<Snowflake>, user: Snowflake) -> Option<&str> {
        let chosen = match guild {
            Some(guild) => self.nicks.get(&(guild, user)),
            None => self.friend_nicks.get(&user),
        };
        let person = self.people.get(&user);

        chosen
            .map(String::as_str)
            .filter(|name| !name.is_empty())
            .or_else(|| person?.global_name.as_deref())
            .or_else(|| person.map(|person| person.username.as_str()))
    }

    fn members(&self, channel: Snowflake) -> BTreeMap<Snowflake, Value> {
        self.rooms
            .members(channel)
            .into_iter()
            .filter_map(|user| {
                let state = self.rooms.state_of(user)?;
                let avatar = self
                    .people
                    .get(&user)
                    .and_then(|person| person.avatar.as_deref());

                let payload = json!({
                    "userId": user.to_string(),
                    "username": self.name(state.guild, user).unwrap_or("Unknown"),
                    "avatarUrl": avatar,
                    "channelId": channel.to_string(),
                    "deaf": state.server_deaf || state.self_deaf,
                    "mute": state.server_mute || state.self_mute,
                    "streaming": state.streaming,
                    "speaking": false,
                });

                Some((user, payload))
            })
            .collect()
    }

    fn own_channel(&self, context: HookContext<'_>) -> Option<Snowflake> {
        let state = self.rooms.state_of(context.session.user_id?)?;
        let ours = context.session.gateway_session.as_deref();

        if let (Some(ours), Some(theirs)) = (ours, state.session.as_deref())
            && ours != theirs
        {
            return None;
        }

        Some(state.channel)
    }

    fn send(&mut self, message: Value) {
        self.effects
            .push(Effect::Socket(SocketRequest::Send(message.to_string())));
    }

    fn greet(&mut self, context: HookContext<'_>) {
        let Some(user) = context.session.user_id else {
            return;
        };

        self.greeted = true;
        self.send(json!({ "cmd": "REGISTER_CONFIG", "userId": user.to_string() }));
        self.send(json!({ "cmd": "STREAMER_MODE", "enabled": false }));
        self.sync(context, true);
    }

    fn sync(&mut self, context: HookContext<'_>, whole: bool) {
        if !self.greeted {
            return;
        }

        let target = self.own_channel(context);
        let members = target
            .map(|channel| self.members(channel))
            .unwrap_or_default();

        if target != self.shown || (whole && target.is_some()) {
            if target.is_some() {
                let states: Vec<&Value> = members.values().collect();

                self.send(json!({ "cmd": "CHANNEL_JOINED", "states": states }));
            } else {
                self.send(json!({ "cmd": "CHANNEL_LEFT" }));
            }
        } else {
            for (user, state) in &members {
                if self.sent.get(user) != Some(state) {
                    self.send(json!({ "cmd": "VOICE_STATE_UPDATE", "state": state }));
                }
            }

            for (user, mut state) in mem::take(&mut self.sent) {
                if !members.contains_key(&user) {
                    state["channelId"] = json!(
                        self.rooms
                            .channel_of(user)
                            .map(|channel| channel.to_string())
                    );
                    self.send(json!({ "cmd": "VOICE_STATE_UPDATE", "state": state }));
                }
            }
        }

        self.shown = target;
        self.sent = members;
    }

    fn chat_message(&mut self, context: HookContext<'_>, data: &Value) {
        let flags = data.get("flags").and_then(Value::as_u64).unwrap_or(0);

        if !self.chat || flags & EPHEMERAL != 0 {
            return;
        }

        let (Some(channel), Some(guild), Some(id), Some(author)) = (
            Snowflake::field(data, "channel_id"),
            Snowflake::field(data, "guild_id"),
            Snowflake::field(data, "id"),
            data.get("author"),
        ) else {
            return;
        };
        let Some(user) = Snowflake::field(author, "id") else {
            return;
        };

        if self.shown != Some(channel)
            || context.session.blocked_users.contains(&user)
            || context.session.ignored_users.contains(&user)
        {
            return;
        }

        let nick = data
            .get("member")
            .and_then(|member| text(member, "nick"))
            .or_else(|| self.name(Some(guild), user))
            .map(str::to_owned);
        let mentions: Vec<Value> = items(data, "mentions")
            .map(|mention| {
                json!({
                    "id": mention.get("id"),
                    "username": mention.get("username"),
                    "global_name": mention.get("global_name"),
                })
            })
            .collect();

        self.send(json!({
            "cmd": "VOICE_CHANNEL_MESSAGE",
            "channel_id": channel.to_string(),
            "channel_name": self.channel_names.get(&channel),
            "guild_name": self.guild_names.get(&guild),
            "message": {
                "id": id.to_string(),
                "type": data.get("type").and_then(Value::as_u64).unwrap_or(0),
                "guild_id": guild.to_string(),
                "content": text(data, "content").unwrap_or_default(),
                "nick": nick,
                "blocked": false,
                "author": {
                    "id": user.to_string(),
                    "username": author.get("username"),
                    "global_name": author.get("global_name"),
                    "avatar": author.get("avatar"),
                },
                "mentions": mentions,
            },
        }));
    }

    fn open(&mut self, now: Timestamp) {
        self.link = Link::Connecting { since: now };
        self.retry_since = None;
        self.effects
            .push(Effect::Socket(SocketRequest::Open { port: self.port }));
    }

    fn retry_pending(&self, now: Timestamp) -> bool {
        self.retry_since
            .is_some_and(|since| within(since, now, RETRY_LOST_MILLIS))
    }

    fn connect_if_idle(&mut self, now: Timestamp) {
        let idle = match self.link {
            Link::Closed => !self.retry_pending(now),
            Link::Connecting { since } => !within(since, now, CONNECT_LOST_MILLIS),
            Link::Open => false,
        };

        if idle {
            self.open(now);
        }
    }

    fn forget_connection(&mut self) {
        self.greeted = false;
        self.chat = false;
        self.shown = None;
        self.sent.clear();
    }

    fn closed(&mut self, now: Timestamp) {
        self.link = Link::Closed;
        self.forget_connection();

        if !self.retry_pending(now) {
            self.retry_since = Some(now);
            self.effects.push(Effect::Timer {
                after_millis: RETRY_MILLIS,
            });
        }
    }

    fn heard(&mut self, message: &str) {
        let Ok(message) = serde_json::from_str::<Value>(message) else {
            return;
        };

        if text(&message, "cmd") == Some("SET_VOICE_CHANNEL_CHAT") {
            self.chat = message.get("enabled").and_then(Value::as_bool) == Some(true);
        }
    }
}

impl Plugin for OrbolayBridge {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn configure(&mut self, settings: &PluginSettings) {
        let port = u16::try_from(settings.integer(PORT)).unwrap_or(DEFAULT_PORT as u16);

        if port != self.port && self.link != Link::Closed {
            self.effects.push(Effect::Socket(SocketRequest::Close));
        }

        self.port = port;
    }

    fn take_effects(&mut self) -> Vec<Effect> {
        mem::take(&mut self.effects)
    }

    fn wants_dispatch(&self, name: &str) -> bool {
        voice_rooms::WATCHED.contains(&name) || WATCHED.contains(&name)
    }

    fn on_dispatch(&mut self, context: HookContext<'_>, event: &mut Dispatch) -> DispatchFlow {
        self.learn(event);
        self.rooms.observe(event);

        if event.is(READY) {
            if self.link == Link::Open {
                self.greet(context);
            } else {
                self.connect_if_idle(context.now);
            }
        } else if event.is(CREATE) {
            self.chat_message(context, &event.data);
        } else {
            self.sync(context, false);
        }

        DispatchFlow::Forward
    }

    fn wants_command(&self, op: Opcode) -> bool {
        op == Opcode::HEARTBEAT
    }

    fn on_command(&mut self, context: HookContext<'_>, _command: &mut GatewayCommand) -> SendFlow {
        self.connect_if_idle(context.now);

        SendFlow::Forward
    }

    fn on_timer(&mut self, context: HookContext<'_>) {
        self.retry_since = None;

        if self.link == Link::Closed {
            self.open(context.now);
        }
    }

    fn on_socket(&mut self, context: HookContext<'_>, event: &SocketEvent) {
        match event {
            SocketEvent::Opened => {
                self.link = Link::Open;
                self.forget_connection();
                self.greet(context);
            }

            SocketEvent::Text(message) => self.heard(message),
            SocketEvent::Closed => self.closed(context.now),
        }
    }
}

#[cfg(test)]
mod tests {
    use vibecord_plugin_api::Session;

    use super::*;
    use crate::testing::{NOW, configured, context, queued, reconfigure};

    fn session() -> Session {
        Session {
            user_id: Some(Snowflake(1)),
            gateway_session: Some("mine".to_owned()),
            blocked_users: [Snowflake(8)].into(),
            ignored_users: [Snowflake(9)].into(),
            ..Session::default()
        }
    }

    fn at(session: &Session, millis: i64) -> HookContext<'_> {
        HookContext {
            session,
            now: Timestamp::from_unix_millis(NOW.unix_millis + millis),
        }
    }

    fn started() -> OrbolayBridge {
        configured(OrbolayBridge::default(), json!({}))
    }

    fn requests(plugin: &mut OrbolayBridge) -> Vec<SocketRequest> {
        queued(plugin).sockets
    }

    fn sent(plugin: &mut OrbolayBridge) -> Vec<Value> {
        requests(plugin)
            .into_iter()
            .map(|request| match request {
                SocketRequest::Send(text) => serde_json::from_str(&text).unwrap(),
                other => panic!("expected a message, not {other:?}"),
            })
            .collect()
    }

    fn commands(messages: &[Value]) -> Vec<&str> {
        messages
            .iter()
            .map(|message| message["cmd"].as_str().unwrap())
            .collect()
    }

    fn event(plugin: &mut OrbolayBridge, name: &str, data: Value) {
        assert!(plugin.wants_dispatch(name));

        plugin.on_dispatch(context(&session()), &mut Dispatch::new(name, None, data));
    }

    fn socket(plugin: &mut OrbolayBridge, event: SocketEvent) {
        plugin.on_socket(context(&session()), &event);
    }

    fn voice(plugin: &mut OrbolayBridge, user: &str, channel: Value, extra: Value) {
        let mut state = json!({
            "user_id": user,
            "guild_id": "7",
            "channel_id": channel,
            "session_id": if user == "1" { "mine" } else { "theirs" },
            "member": { "nick": null, "user": { "id": user, "username": format!("user{user}"), "avatar": "a1" } },
        });

        for (key, value) in extra.as_object().into_iter().flatten() {
            state[key] = value.clone();
        }

        event(plugin, "VOICE_STATE_UPDATE", state);
    }

    fn connected() -> OrbolayBridge {
        let mut plugin = started();

        socket(&mut plugin, SocketEvent::Opened);
        sent(&mut plugin);

        plugin
    }

    fn in_call() -> OrbolayBridge {
        let mut plugin = connected();

        voice(&mut plugin, "1", json!("200"), json!({}));
        sent(&mut plugin);

        plugin
    }

    fn chatting() -> OrbolayBridge {
        let mut plugin = in_call();

        socket(
            &mut plugin,
            SocketEvent::Text(r#"{"cmd":"SET_VOICE_CHANNEL_CHAT","enabled":true}"#.into()),
        );

        plugin
    }

    fn message(author: &str, extra: Value) -> Value {
        let mut message = json!({
            "id": "5",
            "channel_id": "200",
            "guild_id": "7",
            "content": "hi <@1>",
            "author": { "id": author, "username": "kim", "global_name": "Kim" },
            "mentions": [{ "id": "1", "username": "me", "email": "x" }],
        });

        for (key, value) in extra.as_object().into_iter().flatten() {
            message[key] = value.clone();
        }

        message
    }

    #[test]
    fn opening_greets_and_sends_the_call_the_user_is_in() {
        let mut plugin = started();

        voice(&mut plugin, "1", json!("200"), json!({}));
        voice(
            &mut plugin,
            "2",
            json!("200"),
            json!({ "self_mute": true, "member": { "nick": "Boss", "user": { "id": "2", "username": "bo" } } }),
        );
        socket(&mut plugin, SocketEvent::Opened);

        let messages = sent(&mut plugin);

        assert_eq!(
            commands(&messages),
            vec!["REGISTER_CONFIG", "STREAMER_MODE", "CHANNEL_JOINED"]
        );
        assert_eq!(messages[0]["userId"], json!("1"));
        assert_eq!(messages[1]["enabled"], json!(false));
        assert_eq!(
            messages[2]["states"][1],
            json!({
                "userId": "2", "username": "Boss", "avatarUrl": null, "channelId": "200",
                "deaf": false, "mute": true, "streaming": false, "speaking": false,
            })
        );
        assert_eq!(messages[2]["states"][0]["avatarUrl"], json!("a1"));
    }

    #[test]
    fn the_users_own_name_is_known_in_a_call_without_a_server() {
        let mut plugin = connected();

        event(
            &mut plugin,
            "READY",
            json!({ "user": { "id": "1", "username": "me", "avatar": "a1" } }),
        );
        event(
            &mut plugin,
            "VOICE_STATE_UPDATE",
            json!({ "user_id": "1", "channel_id": "300", "session_id": "mine" }),
        );

        let messages = sent(&mut plugin);
        let joined = messages.last().unwrap();

        assert_eq!(joined["cmd"], json!("CHANNEL_JOINED"));
        assert_eq!(joined["states"][0]["username"], json!("me"));
    }

    #[test]
    fn members_joining_changing_and_leaving_are_sent_one_by_one() {
        let mut plugin = in_call();

        voice(&mut plugin, "2", json!("200"), json!({}));

        let joined = sent(&mut plugin);

        voice(&mut plugin, "2", json!("200"), json!({}));

        let unchanged = sent(&mut plugin);

        voice(
            &mut plugin,
            "2",
            json!("200"),
            json!({ "self_deaf": true, "self_stream": true }),
        );

        let changed = sent(&mut plugin);

        voice(&mut plugin, "2", json!("300"), json!({}));

        let moved = sent(&mut plugin);

        voice(&mut plugin, "3", json!("200"), json!({}));
        voice(&mut plugin, "3", json!(null), json!({}));

        let left = sent(&mut plugin);

        voice(&mut plugin, "4", json!("300"), json!({}));

        let elsewhere = sent(&mut plugin);

        assert_eq!(commands(&joined), vec!["VOICE_STATE_UPDATE"]);
        assert_eq!(joined[0]["state"]["username"], json!("user2"));
        assert!(unchanged.is_empty() && elsewhere.is_empty());
        assert_eq!(changed[0]["state"]["deaf"], json!(true));
        assert_eq!(changed[0]["state"]["streaming"], json!(true));
        assert_eq!(moved[0]["state"]["channelId"], json!("300"));
        assert_eq!(left[1]["state"]["userId"], json!("3"));
        assert_eq!(left[1]["state"]["channelId"], json!(null));
    }

    #[test]
    fn the_users_moves_send_the_new_channel_and_leaving_says_left() {
        let mut plugin = in_call();

        voice(&mut plugin, "2", json!("300"), json!({}));
        voice(&mut plugin, "1", json!("300"), json!({}));

        let moved = sent(&mut plugin);

        voice(&mut plugin, "1", json!(null), json!({}));

        let left = sent(&mut plugin);

        assert_eq!(commands(&moved), vec!["CHANNEL_JOINED"]);
        assert_eq!(moved[0]["states"].as_array().map(Vec::len), Some(2));
        assert_eq!(commands(&left), vec!["CHANNEL_LEFT"]);
    }

    #[test]
    fn calls_count_and_another_devices_call_does_not() {
        let mut plugin = connected();

        voice(
            &mut plugin,
            "1",
            json!("200"),
            json!({ "session_id": "phone" }),
        );

        let phone = sent(&mut plugin);

        event(
            &mut plugin,
            "CALL_CREATE",
            json!({ "channel_id": "90", "voice_states": [{ "user_id": "1", "session_id": "mine" }, { "user_id": "2" }] }),
        );

        let call = sent(&mut plugin);

        event(&mut plugin, "CALL_DELETE", json!({ "channel_id": "90" }));

        let ended = sent(&mut plugin);

        assert!(phone.is_empty());
        assert_eq!(commands(&call), vec!["CHANNEL_JOINED"]);
        assert_eq!(call[0]["states"][1]["username"], json!("Unknown"));
        assert_eq!(commands(&ended), vec!["CHANNEL_LEFT"]);
    }

    #[test]
    fn the_greeting_waits_for_ready() {
        let unready = Session::default();
        let mut plugin = started();

        plugin.on_socket(context(&unready), &SocketEvent::Opened);

        assert!(requests(&mut plugin).is_empty());

        event(
            &mut plugin,
            READY,
            json!({
                "users": [{ "id": "2", "username": "bo", "global_name": "Bo" }],
                "guilds": [{ "id": "7", "voice_states": [
                    { "user_id": "1", "channel_id": "200", "session_id": "mine" },
                    { "user_id": "2", "channel_id": "200" },
                ] }],
                "merged_members": [[{ "user_id": "2", "nick": "Boss" }]],
            }),
        );

        let messages = sent(&mut plugin);

        assert_eq!(
            commands(&messages),
            vec!["REGISTER_CONFIG", "STREAMER_MODE", "CHANNEL_JOINED"]
        );
        assert_eq!(messages[2]["states"][1]["username"], json!("Boss"));
    }

    #[test]
    fn chat_goes_over_only_when_asked_for_and_never_from_blocked_people() {
        let mut silent = in_call();
        let mut plugin = chatting();

        event(&mut silent, CREATE, message("2", json!({})));

        for hidden in [
            message("8", json!({})),
            message("9", json!({})),
            message("2", json!({ "channel_id": "300" })),
            message("2", json!({ "flags": 64 })),
            message("2", json!({ "guild_id": null })),
            json!("nonsense"),
        ] {
            event(&mut plugin, CREATE, hidden);
        }

        assert!(requests(&mut silent).is_empty());
        assert!(requests(&mut plugin).is_empty());

        event(&mut plugin, CREATE, message("2", json!({})));

        let messages = sent(&mut plugin);

        assert_eq!(commands(&messages), vec!["VOICE_CHANNEL_MESSAGE"]);
        assert_eq!(messages[0]["message"]["nick"], json!("Kim"));
        assert_eq!(messages[0]["message"]["blocked"], json!(false));
        assert_eq!(messages[0]["message"]["mentions"][0]["email"], json!(null));

        socket(&mut plugin, SocketEvent::Closed);
        socket(&mut plugin, SocketEvent::Opened);
        sent(&mut plugin);
        event(&mut plugin, CREATE, message("2", json!({})));

        assert!(requests(&mut plugin).is_empty());
    }

    #[test]
    fn other_requests_and_malformed_text_are_ignored() {
        let mut plugin = in_call();

        for text in [
            r#"{"cmd":"TOGGLE_MUTE"}"#,
            r#"{"cmd":"DISCONNECT"}"#,
            r#"{"cmd":"NAVIGATE","guild_id":"7"}"#,
            "{",
            "[1]",
        ] {
            socket(&mut plugin, SocketEvent::Text(text.into()));
        }

        assert!(queued(&mut plugin).is_empty());
    }

    #[test]
    fn it_retries_every_five_seconds_with_one_timer_at_a_time() {
        let session = session();
        let open = vec![SocketRequest::Open { port: 6888 }];
        let mut plugin = started();
        let mut heartbeat = GatewayCommand {
            op: Opcode::HEARTBEAT,
            data: json!(1),
        };

        plugin.on_command(at(&session, 0), &mut heartbeat);

        assert_eq!(requests(&mut plugin), open);

        plugin.on_command(at(&session, 100), &mut heartbeat);

        assert!(queued(&mut plugin).is_empty());

        plugin.on_socket(at(&session, 200), &SocketEvent::Closed);
        plugin.on_socket(at(&session, 300), &SocketEvent::Closed);

        assert_eq!(queued(&mut plugin).timers, vec![RETRY_MILLIS]);

        plugin.on_command(at(&session, 400), &mut heartbeat);

        assert!(queued(&mut plugin).is_empty());

        plugin.on_timer(at(&session, 5200));

        assert_eq!(requests(&mut plugin), open);

        plugin.on_socket(at(&session, 5300), &SocketEvent::Closed);
        queued(&mut plugin);
        plugin.on_command(at(&session, 60_000), &mut heartbeat);

        assert_eq!(requests(&mut plugin), open);
    }

    #[test]
    fn a_new_port_reconnects() {
        let session = session();
        let mut idle = started();
        let mut plugin = connected();

        reconfigure(&mut idle, json!({ "port": 7000 }));
        reconfigure(&mut plugin, json!({ "port": 7000 }));

        assert!(requests(&mut idle).is_empty());
        assert_eq!(requests(&mut plugin), vec![SocketRequest::Close]);

        plugin.on_socket(at(&session, 0), &SocketEvent::Closed);
        queued(&mut plugin);
        plugin.on_timer(at(&session, 5000));

        assert_eq!(
            requests(&mut plugin),
            vec![SocketRequest::Open { port: 7000 }]
        );
    }
}
