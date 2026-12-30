use http::Method;
use serde_json::{Value, json};
use vibecord_control::known::who_reacted;
use vibecord_plugin_api::{
    CommandReply, ControlRefusal, Dispatch, DispatchFlow, Effect, Fetch, Fetched, HookContext,
    Invocation, MAX_FETCHES_PER_ROUND, MessageCommand, MessageInvocation, Plugin, PluginMeta,
    PluginSettings, RequestHead, RestResponse, Session, SettingSpec, Snowflake, Timestamp,
    TimestampStyle, percent_decode,
};

use crate::{
    background::{self, Lookups, Settled},
    bounded::Bounded,
    encoding::percent_encode,
    permissions::ChannelAccess,
    routes,
};

const WHO_REACTED: &str = "Who Reacted";
const MAX_REACTIONS_KEY: &str = "max_reactions";
const MAX_REACTORS_KEY: &str = "max_reactors";
const SKIP_READ_ONLY: &str = "skip_read_only";
const DEFAULT_REACTIONS: i64 = 4;
const DEFAULT_REACTORS: i64 = 25;
const MOST_REACTIONS: i64 = MAX_FETCHES_PER_ROUND as i64;
const MOST_REACTORS: i64 = 100;
const REMEMBERED_TIMES: usize = 5000;
const TAG_PREFIX: &str = "reaction:";
const AVATAR_TAG_PREFIX: &str = "avatars:";
const SHOWN_REACTORS: usize = 6;
const TRACKED_MESSAGES: usize = 2000;
const ASKED_AT_MOST: usize = 100;
const NORMAL_REACTION: u64 = 0;
const UNAVAILABLE: &str =
    "Discord no longer has this message (it was deleted, or fetching it failed).";

static META: PluginMeta = PluginMeta {
    id: who_reacted::ID,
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
    settings: &[
        SettingSpec::bool(
            "avatars",
            "Draw the avatars of the first people who reacted with each emoji inside its reaction, before the count.",
            true,
        ),
        SettingSpec::integer(
            MAX_REACTIONS_KEY,
            "How many of a message's reactions Apps > Who Reacted lists.",
            DEFAULT_REACTIONS,
            1,
            MOST_REACTIONS,
        ),
        SettingSpec::integer(
            MAX_REACTORS_KEY,
            "How many people Apps > Who Reacted names for each reaction.",
            DEFAULT_REACTORS,
            1,
            MOST_REACTORS,
        ),
        SettingSpec::bool(
            SKIP_READ_ONLY,
            "Draw no avatars in channels where you may not send messages.",
            false,
        ),
    ],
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

    fn reactions(&self) -> Vec<Value> {
        self.pills
            .iter()
            .filter_map(|pill| {
                let users = pill.users.as_ref().filter(|users| !users.is_empty())?;
                let reactors: Vec<Value> = users.iter().map(Reactor::json).collect();

                Some(json!([pill.emoji.key, reactors]))
            })
            .collect()
    }
}

pub struct WhoReacted {
    avatars: bool,
    max_reactions: usize,
    max_reactors: usize,
    skip_read_only: bool,
    access: ChannelAccess,
    times: Bounded<(Snowflake, String, Snowflake), Timestamp>,
    tracked: Bounded<Snowflake, Tracked>,
    lookups: Lookups<(Snowflake, String), ()>,
    effects: Vec<Effect>,
}

impl Default for WhoReacted {
    fn default() -> Self {
        Self {
            avatars: true,
            max_reactions: DEFAULT_REACTIONS as usize,
            max_reactors: DEFAULT_REACTORS as usize,
            skip_read_only: false,
            access: ChannelAccess::default(),
            times: Bounded::new(REMEMBERED_TIMES),
            tracked: Bounded::new(TRACKED_MESSAGES),
            lookups: Lookups::new(0),
            effects: Vec::new(),
        }
    }
}

fn is_normal_reaction(event: &Value) -> bool {
    event.get("burst").and_then(Value::as_bool) != Some(true)
        && event
            .get("type")
            .and_then(Value::as_u64)
            .is_none_or(|kind| kind == NORMAL_REACTION)
}

impl WhoReacted {
    fn is_read_only(&self, session: &Session, channel: Snowflake) -> bool {
        session
            .user_id
            .and_then(|own| self.access.in_channel(own, channel))
            .is_some_and(|access| !access.may_send())
    }

    fn remember_time(&mut self, event: &Value, now: Timestamp) {
        let (true, Some(message), Some(user), Some(emoji)) = (
            is_normal_reaction(event),
            Snowflake::field(event, "message_id"),
            Snowflake::field(event, "user_id"),
            event.get("emoji").and_then(Emoji::from_json),
        ) else {
            return;
        };

        self.times.insert((message, emoji.key, user), now);
    }

    fn named(&self, message: Snowflake, key: &str, user: &Value) -> Option<String> {
        let name = display_name(user)?;
        let time = Snowflake::field(user, "id")
            .and_then(|user| self.times.get(&(message, key.to_owned(), user)));

        Some(match time {
            Some(time) => format!("{name} ({})", time.markdown(TimestampStyle::Relative)),
            None => name.to_owned(),
        })
    }

    fn reactor_fetches(
        &self,
        invocation: &MessageInvocation<'_>,
        found: &[Reaction],
    ) -> Vec<Fetch> {
        found
            .iter()
            .take(self.max_reactions)
            .enumerate()
            .map(|(index, reaction)| {
                Fetch::discord(
                    Method::GET,
                    format!(
                        "/channels/{}/messages/{}/reactions/{}?limit={}",
                        invocation.channel_id,
                        invocation.message_id,
                        reaction.emoji.route_name,
                        self.max_reactors
                    ),
                )
                .tagged(format!("{TAG_PREFIX}{index}"))
            })
            .collect()
    }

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
        let normal = is_normal_reaction(event);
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

        let mut budget = MAX_FETCHES_PER_ROUND;
        let mut fetches = Vec::new();
        let mut messages = Vec::new();

        for message in asked {
            let Some(tracked) = self.tracked.get(&message) else {
                continue;
            };

            if self.skip_read_only && self.is_read_only(session, tracked.channel) {
                continue;
            }

            for pill in tracked.pills.iter().filter(|pill| pill.needs_fetch()) {
                let request = (message, pill.emoji.key.clone());

                if !self.lookups.ask(request, now, &mut budget) {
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
            }

            let guild = session
                .guild_of_channel(tracked.channel)
                .map(|guild| guild.json());

            messages.push(json!([
                message.json(),
                tracked.reactions(),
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

        let listed = match self.lookups.settle(&(message, key.to_owned()), fetched) {
            Settled::Retry => return,
            Settled::Found(listed) => Some(listed),
            Settled::Refused => None,
        };
        let reactors: Vec<Reactor> = listed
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
        self.max_reactions = settings.integer(MAX_REACTIONS_KEY).unsigned_abs() as usize;
        self.max_reactors = settings.integer(MAX_REACTORS_KEY).unsigned_abs() as usize;
        self.skip_read_only = settings.bool(SKIP_READ_ONLY);
    }

    fn take_effects(&mut self) -> Vec<Effect> {
        std::mem::take(&mut self.effects)
    }

    fn wants_dispatch(&self, name: &str) -> bool {
        let avatar_events = matches!(
            name,
            "MESSAGE_CREATE"
                | "MESSAGE_UPDATE"
                | "MESSAGE_REACTION_REMOVE"
                | "MESSAGE_REACTION_REMOVE_ALL"
                | "MESSAGE_REACTION_REMOVE_EMOJI"
        );

        name == "MESSAGE_REACTION_ADD"
            || (self.avatars
                && (avatar_events || (self.skip_read_only && ChannelAccess::wants(name))))
    }

    fn on_dispatch(&mut self, context: HookContext<'_>, event: &mut Dispatch) -> DispatchFlow {
        match event.name.as_str() {
            "MESSAGE_REACTION_ADD" => {
                self.remember_time(&event.data, context.now);

                if self.avatars {
                    self.react(&event.data, true);
                }
            }

            "MESSAGE_REACTION_REMOVE" => self.react(&event.data, false),
            "MESSAGE_REACTION_REMOVE_ALL" => self.clear(&event.data, None),

            "MESSAGE_REACTION_REMOVE_EMOJI" => {
                let key = event.data.get("emoji").and_then(Emoji::from_json);

                if let Some(key) = key {
                    self.clear(&event.data, Some(&key.key));
                }
            }

            "MESSAGE_CREATE" | "MESSAGE_UPDATE" => self.learn(&event.data),

            name => {
                if let Some(own) = context.session.user_id {
                    self.access.observe(own, name, &event.data);
                }
            }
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

    fn on_control(
        &mut self,
        context: HookContext<'_>,
        name: &str,
        _input: &Value,
    ) -> Result<Value, ControlRefusal> {
        if name.split_whitespace().next() != Some(who_reacted::REACTORS) {
            return Err(ControlRefusal::UnknownControl);
        }

        let answer = self
            .avatars
            .then(|| self.answer(name, context.session, context.now));

        Ok(answer.unwrap_or_default())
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

        CommandReply::fetching(self.reactor_fetches(invocation, &found))
    }

    fn on_fetched(
        &mut self,
        _context: HookContext<'_>,
        invocation: Invocation<'_>,
        fetched: &[Fetched],
    ) -> CommandReply {
        let Invocation::Message(invocation) = invocation else {
            return CommandReply::text(UNAVAILABLE);
        };
        let Some(message) = invocation.message else {
            return CommandReply::text(UNAVAILABLE);
        };

        let found = reactions(message);

        let mut sections: Vec<String> = found
            .iter()
            .take(self.max_reactions)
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

                let names: Vec<String> = users
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|user| self.named(invocation.message_id, &reaction.emoji.key, user))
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

        if found.len() > self.max_reactions {
            sections.push(format!(
                "-# {} more reactions not listed",
                found.len() - self.max_reactions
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
    use crate::testing::{configured, context, fetches, head};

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
    fn the_limits_shape_the_requests_and_the_answer() {
        let session = Session::default();
        let message = message();
        let mut plugin = configured(
            WhoReacted::default(),
            json!({ "max_reactions": 1, "max_reactors": 100 }),
        );

        let asked = plugin.on_message_command(context(&session), &invocation(&message));

        assert_eq!(asked.fetches.len(), 1);
        assert_eq!(
            asked.fetches[0].target,
            FetchTarget::Discord {
                route: "/channels/50/messages/9/reactions/%F0%9F%91%8D?limit=100".into()
            }
        );

        let reply = plugin.on_fetched(
            context(&session),
            Invocation::Message(invocation(&message)),
            &[answered("reaction:0", json!([{ "username": "alice" }]))],
        );

        assert_eq!(
            reply.content,
            "👍 · alice and 2 more\n-# 1 more reactions not listed"
        );
    }

    #[test]
    fn a_reaction_seen_live_shows_its_time() {
        let session = Session::default();
        let message = message();
        let mut plugin = configured(WhoReacted::default(), json!({ "avatars": false }));

        plugin.on_dispatch(
            context(&session),
            &mut reaction("👍", "MESSAGE_REACTION_ADD", 7, 9),
        );

        let reply = plugin.on_fetched(
            context(&session),
            Invocation::Message(invocation(&message)),
            &[answered(
                "reaction:0",
                json!([{ "id": "7", "username": "alice" }, { "id": "8", "username": "bob" }]),
            )],
        );

        assert!(
            reply
                .content
                .starts_with("👍 · alice (<t:1765400000:R>), bob and 1 more")
        );
    }

    fn read_only_server() -> (Session, Dispatch) {
        let session = Session {
            user_id: Some(Snowflake(1)),
            ..Session::default()
        };
        let ready = Dispatch::new(
            "READY",
            None,
            json!({
                "guilds": [{
                    "id": "70",
                    "owner_id": "2",
                    "roles": [{ "id": "70", "permissions": "2048" }],
                    "members": [{ "user_id": "1", "roles": [] }],
                    "channels": [
                        { "id": "50", "type": 0, "permission_overwrites": [
                            { "id": "70", "type": 0, "allow": "0", "deny": "2048" },
                        ] },
                    ],
                }],
            }),
        );

        (session, ready)
    }

    fn avatar_messages(skip: bool) -> usize {
        let (session, mut ready) = read_only_server();
        let mut plugin = configured(WhoReacted::default(), json!({ "skip_read_only": skip }));

        plugin.on_dispatch(context(&session), &mut ready);
        plugin.on_dispatch(
            context(&session),
            &mut reaction("🔥", "MESSAGE_REACTION_ADD", 7, 9),
        );

        plugin
            .on_control(context(&session), "reactors 9", &Value::Null)
            .unwrap()["messages"]
            .as_array()
            .unwrap()
            .len()
    }

    #[test]
    fn read_only_channels_are_left_alone_only_when_asked() {
        assert_eq!(avatar_messages(false), 1);
        assert_eq!(avatar_messages(true), 0);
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

        plugin
            .on_control(context(&session), question, &Value::Null)
            .unwrap()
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
            plugin.on_control(context(&session), "reactors 9", &Value::Null),
            Ok(json!({ "messages": [["9", [["🔥", [["7", "user7"]]]], "50", "70"]] }))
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
            json!({ "messages": [["9", [["🔥", [["7", "user7"]]], ["🐸", [["8", "user8"], ["7", "user7"]]]], "50", null]] })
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
            json!({ "messages": [["9", [["🐸", [["7", "user7"]]]], "50", null]] })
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
            json!({ "messages": [["9", [["👍", [["7", "Alice"], ["8", "bob"]]]], "50", null]] })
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
            json!({ "messages": [["9", [["44", [["7", "alice"]]]], "50", null]] })
        );
        assert!(fetches(&mut plugin).is_empty());
    }

    #[test]
    fn avatars_off_answers_nothing() {
        let session = Session::default();
        let mut plugin = configured(WhoReacted::default(), json!({ "avatars": false }));

        assert_eq!(
            plugin.on_control(context(&session), "reactors 9", &Value::Null),
            Ok(Value::Null)
        );
        assert!(plugin.wants_dispatch("MESSAGE_REACTION_ADD"));
        assert!(!plugin.wants_dispatch("MESSAGE_CREATE"));
    }
}
