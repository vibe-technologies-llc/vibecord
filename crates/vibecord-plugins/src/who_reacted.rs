use std::collections::HashMap;

use http::Method;
use serde_json::{Value, json};
use vibecord_plugin_api::{
    CommandReply, Dispatch, DispatchFlow, Effect, Fetch, Fetched, HookContext, Invocation,
    MessageCommand, MessageInvocation, Plugin, PluginMeta, PluginSettings, RequestHead,
    RestResponse, Session, SettingKind, SettingSpec, Snowflake, Timestamp, percent_decode,
};

use crate::{background, bounded::Bounded, encoding::percent_encode, routes};

pub const REACTORS_QUESTION: &str = "reactors";

const WHO_REACTED: &str = "Who Reacted";
const MAX_REACTIONS: usize = 4;
const REACTORS_PER_EMOJI: usize = 25;
const TAG_PREFIX: &str = "reaction:";
const AVATAR_TAG_PREFIX: &str = "avatars:";
const SHOWN_REACTORS: usize = 6;
const TRACKED_MESSAGES: usize = 2000;
const FETCHES_PER_QUESTION: usize = 8;
const ASKED_AT_MOST: usize = 100;
const NORMAL_REACTION: u64 = 0;
const UNAVAILABLE: &str =
    "Discord no longer has this message (it was deleted, or fetching it failed).";

static META: PluginMeta = PluginMeta {
    id: "who-reacted",
    name: "Who Reacted",
    description: "Shows the avatars of the people who reacted next to a message's reactions (needs the injection layer) and adds Who Reacted to the Apps menu: the people behind each reaction on a message.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[MessageCommand {
        name: WHO_REACTED,
        description: "Lists who added each reaction.",
        icon: None,
    }],
    chat_commands: &[],
    settings: &[SettingSpec {
        key: "avatars",
        description: "Draw the avatars of the first people who reacted after a message's reactions.",
        kind: SettingKind::Bool { default: true },
    }],
};

#[derive(Clone, Debug, PartialEq, Eq)]
struct Emoji {
    key: String,
    shown: String,
    route_name: String,
}

impl Emoji {
    fn from_json(emoji: &Value) -> Option<Self> {
        let name = emoji.get("name").and_then(Value::as_str);

        match emoji.get("id").and_then(Value::as_str) {
            Some(id) => {
                let name = name.unwrap_or("_");
                let animated = emoji.get("animated").and_then(Value::as_bool) == Some(true);

                Some(Self {
                    key: id.to_owned(),
                    shown: format!("<{}:{name}:{id}>", if animated { "a" } else { "" }),
                    route_name: percent_encode(&format!("{name}:{id}")),
                })
            }
            None => {
                let name = name?;

                Some(Self {
                    key: name.to_owned(),
                    shown: name.to_owned(),
                    route_name: percent_encode(name),
                })
            }
        }
    }

    fn from_route(segment: &str) -> Self {
        let decoded = percent_decode(segment);
        let key = match decoded.rsplit_once(':') {
            Some((_, id)) => id.to_owned(),
            None => decoded.clone(),
        };

        Self {
            key,
            shown: decoded.clone(),
            route_name: percent_encode(&decoded),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Reaction {
    emoji: Emoji,
    count: u64,
}

fn normal_count(reaction: &Value) -> u64 {
    reaction
        .get("count_details")
        .and_then(|details| details.get("normal"))
        .or_else(|| reaction.get("count"))
        .and_then(Value::as_u64)
        .unwrap_or(0)
}

fn reactions(message: &Value) -> Vec<Reaction> {
    message
        .get("reactions")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|reaction| {
            Some(Reaction {
                emoji: Emoji::from_json(reaction.get("emoji")?)?,
                count: reaction.get("count").and_then(Value::as_u64).unwrap_or(0),
            })
        })
        .collect()
}

fn display_name(user: &Value) -> Option<&str> {
    ["global_name", "username"]
        .iter()
        .find_map(|key| user.get(*key).and_then(Value::as_str))
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Reactor {
    id: Snowflake,
    name: String,
}

impl Reactor {
    fn from_user(user: &Value) -> Option<Self> {
        Some(Self {
            id: Snowflake::field(user, "id")?,
            name: display_name(user).unwrap_or_default().to_owned(),
        })
    }

    fn json(&self) -> Value {
        json!([self.id.json(), self.name])
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Pill {
    emoji: Emoji,
    count: u64,
    users: Option<Vec<Reactor>>,
}

impl Pill {
    fn needs_fetch(&self) -> bool {
        self.count > 0 && self.users.is_none()
    }

    fn add(&mut self, reactor: Reactor) {
        self.count += 1;

        if let Some(users) = self.users.as_mut()
            && users.len() < SHOWN_REACTORS
            && !users.iter().any(|known| known.id == reactor.id)
        {
            users.push(reactor);
        }
    }

    fn remove(&mut self, user: Snowflake) {
        self.count = self.count.saturating_sub(1);

        if let Some(users) = self.users.as_mut() {
            users.retain(|known| known.id != user);

            if (users.len() as u64) < self.count.min(SHOWN_REACTORS as u64) {
                self.users = None;
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Tracked {
    channel: Snowflake,
    pills: Vec<Pill>,
}

impl Tracked {
    fn pill(&mut self, key: &str) -> Option<&mut Pill> {
        self.pills.iter_mut().find(|pill| pill.emoji.key == key)
    }

    fn reactors(&self) -> Vec<&Reactor> {
        let mut shown: Vec<&Reactor> = Vec::new();

        for reactor in self
            .pills
            .iter()
            .filter_map(|pill| pill.users.as_ref())
            .flatten()
        {
            if shown.len() == SHOWN_REACTORS {
                break;
            }

            if !shown.iter().any(|known| known.id == reactor.id) {
                shown.push(reactor);
            }
        }

        shown
    }
}

pub struct WhoReacted {
    avatars: bool,
    tracked: Bounded<Snowflake, Tracked>,
    requested: HashMap<(Snowflake, String), Timestamp>,
    effects: Vec<Effect>,
}

impl Default for WhoReacted {
    fn default() -> Self {
        Self {
            avatars: true,
            tracked: Bounded::new(TRACKED_MESSAGES),
            requested: HashMap::new(),
            effects: Vec::new(),
        }
    }
}

impl WhoReacted {
    fn learn(&mut self, message: &Value) {
        let (Some(id), Some(channel)) = (
            Snowflake::field(message, "id"),
            Snowflake::field(message, "channel_id"),
        ) else {
            return;
        };

        let known = self.tracked.get(&id);

        if known.is_some() && message.get("reactions").is_none() {
            return;
        }

        let pills = message
            .get("reactions")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|reaction| {
                let emoji = Emoji::from_json(reaction.get("emoji")?)?;
                let count = normal_count(reaction);

                let earlier = known
                    .and_then(|tracked| {
                        tracked
                            .pills
                            .iter()
                            .find(|pill| pill.emoji.key == emoji.key && pill.count == count)
                    })
                    .and_then(|pill| pill.users.clone());

                (count > 0).then_some(Pill {
                    emoji,
                    count,
                    users: earlier,
                })
            })
            .collect();

        self.tracked.insert(id, Tracked { channel, pills });
    }

    fn react(&mut self, event: &Value, added: bool) {
        let normal = event.get("burst").and_then(Value::as_bool) != Some(true)
            && event
                .get("type")
                .and_then(Value::as_u64)
                .is_none_or(|kind| kind == NORMAL_REACTION);
        let (Some(message), Some(channel), Some(user), Some(emoji)) = (
            Snowflake::field(event, "message_id"),
            Snowflake::field(event, "channel_id"),
            Snowflake::field(event, "user_id"),
            event.get("emoji").and_then(Emoji::from_json),
        ) else {
            return;
        };

        if !normal {
            return;
        }

        let name = event
            .get("member")
            .and_then(|member| member.get("user"))
            .and_then(display_name)
            .unwrap_or_default()
            .to_owned();

        let Some(tracked) = self.tracked.get_mut(&message) else {
            if added {
                self.tracked.insert(
                    message,
                    Tracked {
                        channel,
                        pills: vec![Pill {
                            emoji,
                            count: 1,
                            users: None,
                        }],
                    },
                );
            }

            return;
        };

        match (tracked.pill(&emoji.key), added) {
            (Some(pill), true) => pill.add(Reactor { id: user, name }),
            (Some(pill), false) => pill.remove(user),
            (None, true) => tracked.pills.push(Pill {
                emoji,
                count: 1,
                users: Some(vec![Reactor { id: user, name }]),
            }),
            (None, false) => {}
        }

        tracked.pills.retain(|pill| pill.count > 0);
    }

    fn clear(&mut self, event: &Value, only: Option<&str>) {
        let Some(tracked) = Snowflake::field(event, "message_id")
            .and_then(|message| self.tracked.get_mut(&message))
        else {
            return;
        };

        match only {
            Some(key) => tracked.pills.retain(|pill| pill.emoji.key != key),
            None => tracked.pills.clear(),
        }
    }

    fn listed(&mut self, head: &RequestHead, users: &Value) {
        let Some(segments) = head.route_segments() else {
            return;
        };
        let [_, channel, _, message, _, emoji] = segments.as_slice() else {
            return;
        };
        let first_page = head.query_value("after").is_none()
            && head
                .query_value("type")
                .is_none_or(|kind| kind == NORMAL_REACTION.to_string());

        let (Ok(channel), Ok(message), Some(users)) =
            (channel.parse(), message.parse(), users.as_array())
        else {
            return;
        };

        if !first_page {
            return;
        }

        let emoji = Emoji::from_route(emoji);
        let reactors: Vec<Reactor> = users
            .iter()
            .filter_map(Reactor::from_user)
            .take(SHOWN_REACTORS)
            .collect();

        if !self.tracked.contains(&message) {
            self.tracked.insert(
                message,
                Tracked {
                    channel,
                    pills: Vec::new(),
                },
            );
        }

        let Some(tracked) = self.tracked.get_mut(&message) else {
            return;
        };

        match tracked.pill(&emoji.key) {
            Some(pill) => {
                pill.count = pill.count.max(reactors.len() as u64);
                pill.users = Some(reactors);
            }
            None if !reactors.is_empty() => tracked.pills.push(Pill {
                emoji,
                count: reactors.len() as u64,
                users: Some(reactors),
            }),
            None => {}
        }
    }

    fn answer(&mut self, question: &str, session: &Session, now: Timestamp) -> Value {
        let asked: Vec<Snowflake> = question
            .split_whitespace()
            .skip(1)
            .filter_map(|id| id.parse().ok())
            .take(ASKED_AT_MOST)
            .collect();

        self.requested
            .retain(|_, since| background::in_flight(*since, now));

        let mut fetches = Vec::new();
        let mut messages = Vec::new();

        for message in asked {
            let Some(tracked) = self.tracked.get(&message) else {
                continue;
            };

            for pill in tracked.pills.iter().filter(|pill| pill.needs_fetch()) {
                let request = (message, pill.emoji.key.clone());

                if fetches.len() == FETCHES_PER_QUESTION || self.requested.contains_key(&request) {
                    continue;
                }

                fetches.push(
                    Fetch::discord(
                        Method::GET,
                        format!(
                            "/channels/{}/messages/{message}/reactions/{}?limit={SHOWN_REACTORS}",
                            tracked.channel, pill.emoji.route_name
                        ),
                    )
                    .tagged(format!("{AVATAR_TAG_PREFIX}{message}:{}", pill.emoji.key)),
                );
                self.requested.insert(request, now);
            }

            let reactors: Vec<Value> = tracked
                .reactors()
                .iter()
                .map(|reactor| reactor.json())
                .collect();

            let guild = session
                .guild_of_channel(tracked.channel)
                .map(|guild| guild.json());

            messages.push(json!([
                message.json(),
                reactors,
                tracked.channel.json(),
                guild
            ]));
        }

        background::queue(&mut self.effects, fetches);

        json!({ "messages": messages })
    }

    fn fetched_reactors(&mut self, fetched: &Fetched) {
        let Some((message, key)) = fetched
            .fetch
            .tag
            .strip_prefix(AVATAR_TAG_PREFIX)
            .and_then(|rest| rest.split_once(':'))
        else {
            return;
        };
        let Ok(message) = message.parse::<Snowflake>() else {
            return;
        };

        self.requested.remove(&(message, key.to_owned()));

        if background::retry_later(fetched) {
            return;
        }

        let reactors: Vec<Reactor> = fetched
            .response()
            .filter(|response| response.is_success())
            .and_then(|response| response.json())
            .as_ref()
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Reactor::from_user)
            .take(SHOWN_REACTORS)
            .collect();

        if let Some(pill) = self
            .tracked
            .get_mut(&message)
            .and_then(|tracked| tracked.pill(key))
        {
            pill.users = Some(reactors);
        }
    }
}

fn is_reaction_list(head: &RequestHead) -> bool {
    head.matches(
        &Method::GET,
        &["channels", "*", "messages", "*", "reactions", "*"],
    )
}

impl Plugin for WhoReacted {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn configure(&mut self, settings: &PluginSettings) {
        self.avatars = settings.bool("avatars");
    }

    fn take_effects(&mut self) -> Vec<Effect> {
        std::mem::take(&mut self.effects)
    }

    fn wants_dispatch(&self, name: &str) -> bool {
        self.avatars
            && matches!(
                name,
                "MESSAGE_CREATE"
                    | "MESSAGE_UPDATE"
                    | "MESSAGE_REACTION_ADD"
                    | "MESSAGE_REACTION_REMOVE"
                    | "MESSAGE_REACTION_REMOVE_ALL"
                    | "MESSAGE_REACTION_REMOVE_EMOJI"
            )
    }

    fn on_dispatch(&mut self, _context: HookContext<'_>, event: &mut Dispatch) -> DispatchFlow {
        match event.name.as_str() {
            "MESSAGE_REACTION_ADD" => self.react(&event.data, true),
            "MESSAGE_REACTION_REMOVE" => self.react(&event.data, false),
            "MESSAGE_REACTION_REMOVE_ALL" => self.clear(&event.data, None),
            "MESSAGE_REACTION_REMOVE_EMOJI" => {
                let key = event.data.get("emoji").and_then(Emoji::from_json);

                if let Some(key) = key {
                    self.clear(&event.data, Some(&key.key));
                }
            }
            _ => self.learn(&event.data),
        }

        DispatchFlow::Forward
    }

    fn wants_response(&self, head: &RequestHead) -> bool {
        self.avatars && (routes::is_message_list(head) || is_reaction_list(head))
    }

    fn on_response(
        &mut self,
        _context: HookContext<'_>,
        head: &RequestHead,
        response: &mut RestResponse,
    ) {
        let Some(body) = response.body.as_ref() else {
            return;
        };

        if is_reaction_list(head) {
            self.listed(head, body);
            return;
        }

        for message in body.as_array().into_iter().flatten() {
            self.learn(message);
        }
    }

    fn on_query(&mut self, context: HookContext<'_>, question: &str) -> Option<Value> {
        let asks_reactors = question.split_whitespace().next() == Some(REACTORS_QUESTION);

        (self.avatars && asks_reactors).then(|| self.answer(question, context.session, context.now))
    }

    fn on_background_fetched(
        &mut self,
        _context: HookContext<'_>,
        fetched: &[Fetched],
    ) -> Vec<Dispatch> {
        for item in fetched {
            self.fetched_reactors(item);
        }

        Vec::new()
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
                            invocation.channel_id, invocation.message_id, reaction.emoji.route_name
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
                    return format!(
                        "{} · Discord did not send who reacted.",
                        reaction.emoji.shown
                    );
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
                let mut line = format!("{} · {}", reaction.emoji.shown, names.join(", "));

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
    use vibecord_plugin_api::{FetchResponse, FetchTarget, Session};

    use super::*;
    use crate::testing::{configured, context, head};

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

        let reply =
            WhoReacted::default().on_message_command(context(&session), &invocation(&message));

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

        let reply = WhoReacted::default().on_fetched(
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
            WhoReacted::default()
                .on_message_command(context(&session), &invocation(&bare))
                .content,
            "No one has reacted to this message."
        );
    }

    fn plugin() -> WhoReacted {
        configured(WhoReacted::default(), json!({}))
    }

    fn reaction(name: &str, event: &str, user: u64, message: u64) -> Dispatch {
        Dispatch::new(
            event,
            None,
            json!({
                "user_id": user.to_string(),
                "channel_id": "50",
                "message_id": message.to_string(),
                "emoji": { "id": null, "name": name },
                "burst": false,
                "type": 0,
                "member": { "user": { "id": user.to_string(), "username": format!("user{user}") } },
            }),
        )
    }

    fn asked(plugin: &mut WhoReacted, question: &str) -> Value {
        let session = Session::default();

        plugin.on_query(context(&session), question).unwrap()
    }

    fn fetches(plugin: &mut WhoReacted) -> Vec<Fetch> {
        plugin
            .take_effects()
            .into_iter()
            .flat_map(|effect| match effect {
                Effect::Fetch(fetches) => fetches,
                _ => Vec::new(),
            })
            .collect()
    }

    #[test]
    fn an_answer_names_the_message_s_channel_and_server() {
        let mut session = Session::default();
        let mut plugin = plugin();

        session
            .channel_guilds
            .insert("50".parse().unwrap(), "70".parse().unwrap());

        let mut created = Dispatch::new(
            "MESSAGE_CREATE",
            None,
            json!({ "id": "9", "channel_id": "50", "content": "hi" }),
        );

        plugin.on_dispatch(context(&session), &mut created);
        plugin.on_dispatch(
            context(&session),
            &mut reaction("🔥", "MESSAGE_REACTION_ADD", 7, 9),
        );

        assert_eq!(
            plugin.on_query(context(&session), "reactors 9"),
            Some(json!({ "messages": [["9", [["7", "user7"]], "50", "70"]] }))
        );
    }

    #[test]
    fn reactions_seen_on_the_gateway_answer_who_reacted() {
        let session = Session::default();
        let mut plugin = plugin();

        let mut created = Dispatch::new(
            "MESSAGE_CREATE",
            None,
            json!({ "id": "9", "channel_id": "50", "content": "hi" }),
        );

        plugin.on_dispatch(context(&session), &mut created);
        plugin.on_dispatch(
            context(&session),
            &mut reaction("🔥", "MESSAGE_REACTION_ADD", 7, 9),
        );
        plugin.on_dispatch(
            context(&session),
            &mut reaction("🐸", "MESSAGE_REACTION_ADD", 8, 9),
        );
        plugin.on_dispatch(
            context(&session),
            &mut reaction("🐸", "MESSAGE_REACTION_ADD", 7, 9),
        );

        assert_eq!(
            asked(&mut plugin, "reactors 9 10"),
            json!({ "messages": [["9", [["7", "user7"], ["8", "user8"]], "50", null]] })
        );
        assert!(fetches(&mut plugin).is_empty());

        plugin.on_dispatch(
            context(&session),
            &mut reaction("🔥", "MESSAGE_REACTION_REMOVE", 7, 9),
        );
        plugin.on_dispatch(
            context(&session),
            &mut reaction("🐸", "MESSAGE_REACTION_REMOVE", 8, 9),
        );

        assert_eq!(
            asked(&mut plugin, "reactors 9"),
            json!({ "messages": [["9", [["7", "user7"]], "50", null]] })
        );
    }

    #[test]
    fn super_reactions_are_left_out() {
        let session = Session::default();
        let mut plugin = plugin();

        let mut created = Dispatch::new(
            "MESSAGE_CREATE",
            None,
            json!({ "id": "9", "channel_id": "50" }),
        );
        let mut burst = reaction("🔥", "MESSAGE_REACTION_ADD", 7, 9);

        burst.data["burst"] = json!(true);
        burst.data["type"] = json!(1);

        plugin.on_dispatch(context(&session), &mut created);
        plugin.on_dispatch(context(&session), &mut burst);

        assert_eq!(
            asked(&mut plugin, "reactors 9"),
            json!({ "messages": [["9", [], "50", null]] })
        );
    }

    #[test]
    fn older_reactions_are_fetched_once_when_asked_about() {
        let session = Session::default();
        let mut plugin = plugin();

        let mut page = RestResponse {
            status: 200,
            body: Some(json!([{
                "id": "9",
                "channel_id": "50",
                "reactions": [{ "count": 2, "count_details": { "normal": 2, "burst": 0 }, "emoji": { "id": null, "name": "👍" } }],
            }])),
        };

        plugin.on_response(
            context(&session),
            &head(Method::GET, "/api/v9/channels/50/messages"),
            &mut page,
        );

        assert_eq!(
            asked(&mut plugin, "reactors 9"),
            json!({ "messages": [["9", [], "50", null]] })
        );

        let sent = fetches(&mut plugin);

        assert_eq!(
            sent[0].target,
            FetchTarget::Discord {
                route: "/channels/50/messages/9/reactions/%F0%9F%91%8D?limit=6".into()
            }
        );

        asked(&mut plugin, "reactors 9");

        assert!(fetches(&mut plugin).is_empty());

        plugin.on_background_fetched(
            context(&session),
            &[Fetched {
                fetch: sent[0].clone(),
                result: Ok(FetchResponse {
                    status: 200,
                    content_type: Some("application/json".into()),
                    body: serde_json::to_vec(&json!([
                        { "id": "7", "username": "alice", "global_name": "Alice" },
                        { "id": "8", "username": "bob" },
                    ]))
                    .unwrap(),
                }),
            }],
        );

        assert_eq!(
            asked(&mut plugin, "reactors 9"),
            json!({ "messages": [["9", [["7", "Alice"], ["8", "bob"]], "50", null]] })
        );
    }

    #[test]
    fn phoenix_s_own_reaction_list_is_kept() {
        let session = Session::default();
        let mut plugin = plugin();

        let mut listed = RestResponse {
            status: 200,
            body: Some(json!([{ "id": "7", "username": "alice" }])),
        };

        plugin.on_response(
            context(&session),
            &head(
                Method::GET,
                "/api/v9/channels/50/messages/9/reactions/blob%3A44",
            ),
            &mut listed,
        );

        assert_eq!(
            asked(&mut plugin, "reactors 9"),
            json!({ "messages": [["9", [["7", "alice"]], "50", null]] })
        );
        assert!(fetches(&mut plugin).is_empty());
    }

    #[test]
    fn avatars_off_answers_nothing() {
        let session = Session::default();
        let mut plugin = configured(WhoReacted::default(), json!({ "avatars": false }));

        assert!(plugin.on_query(context(&session), "reactors 9").is_none());
        assert!(!plugin.wants_dispatch("MESSAGE_REACTION_ADD"));
    }
}
