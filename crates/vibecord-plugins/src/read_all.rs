use std::collections::{HashMap, VecDeque};

use http::Method;
use serde_json::{Value, json};
use vibecord_plugin_api::{
    ChatCommand, ChatInvocation, CommandReply, Dispatch, DispatchFlow, Effect, Fetch,
    FetchResponse, Fetched, GatewayCommand, HookContext, Opcode, Plugin, PluginMeta, RequestHead,
    SendFlow, Snowflake, Timestamp,
};

use crate::background;

const COMMAND: &str = "read-all";
pub const READ_ALL_ACTION: &str = "read_all";
const ACK_BULK_ROUTE: &str = "/read-states/ack-bulk";
const ACK_ROUTE: &[&str] = &["channels", "*", "messages", "*", "ack"];
const CHUNK: usize = 100;
const CHANNEL_READ_STATE: u64 = 0;
const DEFAULT_RETRY_MILLIS: i64 = 5_000;
const SHORTEST_RETRY_MILLIS: i64 = 250;
const LONGEST_RETRY_MILLIS: i64 = 60_000;
const ATTEMPTS_PER_CHUNK: u32 = 5;
const WATCHED: &[&str] = &[
    "READY",
    "GUILD_CREATE",
    "GUILD_DELETE",
    "CHANNEL_CREATE",
    "THREAD_CREATE",
    "CHANNEL_DELETE",
    "THREAD_DELETE",
    "MESSAGE_CREATE",
    "MESSAGE_ACK",
    "CHANNEL_UNREAD_UPDATE",
];

type EmptyVersion = fn() -> Value;
type Ack = (Snowflake, Snowflake);

const CACHE_VERSIONS: &[(&str, EmptyVersion)] = &[
    ("guild_versions", || json!({})),
    ("read_state_version", || json!(0)),
    ("highest_last_message_id", || json!("0")),
    ("private_channels_version", || json!("0")),
];

static META: PluginMeta = PluginMeta {
    id: "read-all",
    name: "Read All",
    description: "Adds /read-all and a Read All button under Home in the server list (in-client layer), which mark every unread channel and DM as read. Needs a Discord restart after turning it on, since it learns read states at login, and asks Discord for the whole login state instead of Phoenix's cached changes, so startup fetches more on accounts in many servers.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    settings: &[],
    message_commands: &[],
    chat_commands: &[ChatCommand {
        name: COMMAND,
        description: "Mark every unread channel and DM as read",
        options: &[],
    }],
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Channel {
    last_message: Option<Snowflake>,
    read_up_to: Option<Snowflake>,
    guild: Option<Snowflake>,
    private: bool,
}

impl Channel {
    fn unread(&self, joined: Option<Snowflake>) -> Option<Snowflake> {
        let last = self.last_message?;

        match self.read_up_to.or(joined) {
            Some(read) if read >= last => None,
            Some(_) => Some(last),
            None if self.private => Some(last),
            None => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Place {
    Private,
    Guild(Option<Snowflake>),
}

impl Place {
    fn of_event(data: &Value) -> Self {
        match Snowflake::field(data, "guild_id") {
            Some(guild) => Self::Guild(Some(guild)),
            None => Self::Private,
        }
    }
}

#[derive(Debug)]
struct Chunk {
    serial: u64,
    acks: Vec<Ack>,
}

#[derive(Debug, PartialEq, Eq)]
enum Settled {
    Accepted(Vec<Ack>),
    Waiting,
    Refused,
}

#[derive(Debug, Default)]
struct Outbox {
    chunks: VecDeque<Chunk>,
    next_serial: u64,
    in_flight: Option<(u64, Timestamp)>,
    resume_at: Option<Timestamp>,
    failures: u32,
}

impl Outbox {
    fn chunk(&mut self, acks: Vec<Ack>) -> Chunk {
        self.next_serial += 1;

        Chunk {
            serial: self.next_serial,
            acks,
        }
    }

    fn replace(&mut self, acks: &[Ack]) {
        let chunks: Vec<Chunk> = acks
            .chunks(CHUNK)
            .map(|acks| self.chunk(acks.to_vec()))
            .collect();

        self.chunks = chunks.into();
        self.failures = 0;
    }

    fn is_idle(&self) -> bool {
        self.chunks.is_empty()
    }

    fn next_fetch(&mut self, now: Timestamp) -> Option<Fetch> {
        if let Some((_, asked)) = self.in_flight
            && background::in_flight(asked, now)
        {
            return None;
        }

        if self.resume_at.is_some_and(|at| now < at) {
            return None;
        }

        let chunk = self.chunks.front()?;

        self.in_flight = Some((chunk.serial, now));
        self.resume_at = None;

        Some(
            Fetch::discord(Method::POST, ACK_BULK_ROUTE)
                .json(chunk_body(&chunk.acks))
                .tagged(chunk.serial.to_string()),
        )
    }

    fn settle(&mut self, fetched: &Fetched, now: Timestamp) -> Settled {
        let serial = fetched.fetch.tag.parse::<u64>().ok();

        if self.in_flight.map(|(flying, _)| flying) == serial {
            self.in_flight = None;
        }

        let position =
            serial.and_then(|serial| self.chunks.iter().position(|chunk| chunk.serial == serial));

        if matches!(&fetched.result, Ok(response) if response.is_success()) {
            if let Some(position) = position {
                self.chunks.remove(position);
            }

            self.failures = 0;

            return Settled::Accepted(acked_in(&fetched.fetch));
        }

        let Some(position) = position else {
            return Settled::Refused;
        };

        if background::retry_later(fetched) {
            self.failures += 1;

            if self.failures < ATTEMPTS_PER_CHUNK {
                self.resume_at = Some(Timestamp::from_unix_millis(
                    now.unix_millis + retry_delay(fetched),
                ));

                return Settled::Waiting;
            }

            self.failures = 0;
            self.chunks.remove(position);

            return Settled::Refused;
        }

        let Some(refused) = self.chunks.remove(position) else {
            return Settled::Refused;
        };

        if refused.acks.len() > 1 {
            let (first, second) = refused.acks.split_at(refused.acks.len() / 2);
            let second = self.chunk(second.to_vec());
            let first = self.chunk(first.to_vec());

            self.chunks.insert(position, second);
            self.chunks.insert(position, first);
        }

        Settled::Refused
    }
}

fn retry_delay(fetched: &Fetched) -> i64 {
    fetched
        .response()
        .and_then(FetchResponse::json)
        .and_then(|body| body.get("retry_after").and_then(Value::as_f64))
        .map(|seconds| (seconds * 1000.0).ceil() as i64)
        .unwrap_or(DEFAULT_RETRY_MILLIS)
        .clamp(SHORTEST_RETRY_MILLIS, LONGEST_RETRY_MILLIS)
}

#[derive(Default)]
pub struct ReadAll {
    seen_ready: bool,
    read_states_complete: bool,
    channels: HashMap<Snowflake, Channel>,
    joined: HashMap<Snowflake, Snowflake>,
    outbox: Outbox,
    effects: Vec<Effect>,
}

fn array<'a>(value: &'a Value, key: &str) -> impl Iterator<Item = &'a Value> {
    value
        .get(key)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
}

impl ReadAll {
    fn learn_channel(&mut self, id: Snowflake, place: Place) -> &mut Channel {
        let entry = self.channels.entry(id).or_default();

        match place {
            Place::Private => entry.private = true,
            Place::Guild(guild) => entry.guild = entry.guild.or(guild),
        }

        entry
    }

    fn observe_channel(&mut self, channel: &Value, place: Place) {
        let Some(id) = Snowflake::field(channel, "id") else {
            return;
        };
        let last = Snowflake::field(channel, "last_message_id");
        let entry = self.learn_channel(id, place);

        entry.last_message = entry.last_message.max(last);
    }

    fn read_exactly_to(&mut self, channel: Snowflake, message: Snowflake) {
        let entry = self.channels.entry(channel).or_default();

        entry.read_up_to = Some(message);
        entry.last_message = entry.last_message.max(Some(message));
    }

    fn observe_guild(&mut self, guild: &Value) {
        let id = Snowflake::field(guild, "id");
        let joined = guild
            .get("joined_at")
            .and_then(Value::as_str)
            .and_then(Timestamp::parse_iso8601)
            .map(|moment| Snowflake::minted(moment, 0));

        if let (Some(id), Some(joined)) = (id, joined) {
            self.joined.insert(id, joined);
        }

        for channel in array(guild, "channels").chain(array(guild, "threads")) {
            self.observe_channel(channel, Place::Guild(id));
        }
    }

    fn forget_guild(&mut self, guild: &Value) {
        let unavailable = guild
            .get("unavailable")
            .and_then(Value::as_bool)
            .unwrap_or(false);

        let Some(id) = Snowflake::field(guild, "id").filter(|_| !unavailable) else {
            return;
        };

        self.joined.remove(&id);
        self.channels.retain(|_, channel| channel.guild != Some(id));
    }

    fn mark_read(&mut self, channel: Snowflake, message: Snowflake) {
        let entry = self.channels.entry(channel).or_default();

        entry.read_up_to = entry.read_up_to.max(Some(message));
        entry.last_message = entry.last_message.max(Some(message));
    }

    fn observe_message(&mut self, context: &HookContext<'_>, data: &Value) {
        let (Some(channel), Some(message)) = (
            Snowflake::field(data, "channel_id"),
            Snowflake::field(data, "id"),
        ) else {
            return;
        };
        let mine = data
            .pointer("/author/id")
            .and_then(Snowflake::from_json)
            .is_some_and(|author| context.session.is_self(author));

        self.learn_channel(channel, Place::of_event(data));

        if mine {
            self.mark_read(channel, message);
        } else {
            let entry = self.channels.entry(channel).or_default();

            entry.last_message = entry.last_message.max(Some(message));
        }
    }

    fn observe_ready(&mut self, data: &Value) {
        self.channels.clear();
        self.joined.clear();
        self.seen_ready = true;

        for guild in array(data, "guilds") {
            self.observe_guild(guild);
        }

        for channel in array(data, "private_channels") {
            self.observe_channel(channel, Place::Private);
        }

        self.read_states_complete = data
            .pointer("/read_state/partial")
            .and_then(Value::as_bool)
            .is_some_and(|partial| !partial);

        let entries = data
            .pointer("/read_state/entries")
            .or_else(|| data.get("read_state"))
            .and_then(Value::as_array)
            .into_iter()
            .flatten();

        for entry in entries {
            let kind = entry
                .get("read_state_type")
                .and_then(Value::as_u64)
                .unwrap_or(CHANNEL_READ_STATE);

            if kind != CHANNEL_READ_STATE {
                continue;
            }

            if let Some(channel) = Snowflake::field(entry, "id") {
                let read = Snowflake::field(entry, "last_message_id");
                let state = self.channels.entry(channel).or_default();

                state.read_up_to = state.read_up_to.max(read).or(Some(Snowflake(0)));
            }
        }
    }

    fn joined(&self, channel: &Channel) -> Option<Snowflake> {
        let guild = channel.guild.filter(|_| self.read_states_complete)?;

        self.joined.get(&guild).copied()
    }

    fn unread(&self) -> Vec<Ack> {
        let mut unread: Vec<Ack> = self
            .channels
            .iter()
            .filter_map(|(id, channel)| Some((*id, channel.unread(self.joined(channel))?)))
            .collect();

        unread.sort();
        unread
    }

    fn start(&mut self, now: Timestamp) -> usize {
        let unread = self.unread();

        if !unread.is_empty() {
            self.outbox.replace(&unread);
            self.pump(now);
        }

        unread.len()
    }

    fn pump(&mut self, now: Timestamp) {
        if let Some(fetch) = self.outbox.next_fetch(now) {
            self.effects.push(Effect::Fetch(vec![fetch]));
        }
    }
}

fn chunk_body(chunk: &[Ack]) -> Value {
    json!({
        "read_states": chunk
            .iter()
            .map(|(channel, message)| json!({
                "channel_id": channel.json(),
                "message_id": message.json(),
                "read_state_type": CHANNEL_READ_STATE,
            }))
            .collect::<Vec<_>>(),
    })
}

fn ask_for_a_full_ready(identify: &mut Value) {
    let Some(state) = identify
        .get_mut("client_state")
        .and_then(Value::as_object_mut)
    else {
        return;
    };

    for (key, empty) in CACHE_VERSIONS {
        if state.contains_key(*key) {
            state.insert((*key).to_owned(), empty());
        }
    }
}

fn acked_in(fetch: &Fetch) -> Vec<Ack> {
    fetch
        .body
        .as_ref()
        .map(|body| {
            array(body, "read_states")
                .filter_map(|state| {
                    Some((
                        Snowflake::field(state, "channel_id")?,
                        Snowflake::field(state, "message_id")?,
                    ))
                })
                .collect()
        })
        .unwrap_or_default()
}

impl Plugin for ReadAll {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn wants_dispatch(&self, name: &str) -> bool {
        WATCHED.contains(&name)
    }

    fn on_dispatch(&mut self, context: HookContext<'_>, event: &mut Dispatch) -> DispatchFlow {
        let data = &event.data;

        match event.name.as_str() {
            "READY" => self.observe_ready(data),
            "GUILD_CREATE" => self.observe_guild(data),
            "GUILD_DELETE" => self.forget_guild(data),

            "CHANNEL_CREATE" | "THREAD_CREATE" => {
                self.observe_channel(data, Place::of_event(data));
            }

            "CHANNEL_DELETE" | "THREAD_DELETE" => {
                if let Some(id) = Snowflake::field(data, "id") {
                    self.channels.remove(&id);
                }
            }

            "MESSAGE_CREATE" => self.observe_message(&context, data),

            "MESSAGE_ACK" => {
                if let (Some(channel), Some(message)) = (
                    Snowflake::field(data, "channel_id"),
                    Snowflake::field(data, "message_id"),
                ) {
                    self.read_exactly_to(channel, message);
                }
            }

            "CHANNEL_UNREAD_UPDATE" => {
                let guild = Snowflake::field(data, "guild_id");

                for update in array(data, "channel_unread_updates") {
                    self.observe_channel(update, Place::Guild(guild));
                }
            }

            _ => {}
        }

        self.pump(context.now);

        DispatchFlow::Forward
    }

    fn wants_request_target(&self, head: &RequestHead) -> bool {
        head.matches(&Method::POST, ACK_ROUTE)
    }

    fn on_request_target(&mut self, _context: HookContext<'_>, head: &mut RequestHead) {
        let acked = head.route_segments().and_then(|segments| {
            Some((
                segments.get(1)?.parse().ok()?,
                segments.get(3)?.parse().ok()?,
            ))
        });

        if let Some((channel, message)) = acked {
            self.read_exactly_to(channel, message);
        }
    }

    fn wants_command(&self, op: Opcode) -> bool {
        op == Opcode::IDENTIFY || (op == Opcode::HEARTBEAT && !self.outbox.is_idle())
    }

    fn on_command(&mut self, context: HookContext<'_>, command: &mut GatewayCommand) -> SendFlow {
        if command.op == Opcode::IDENTIFY {
            ask_for_a_full_ready(&mut command.data);
        }

        self.pump(context.now);

        SendFlow::Forward
    }

    fn on_chat_command(
        &mut self,
        context: HookContext<'_>,
        _invocation: &ChatInvocation<'_>,
    ) -> CommandReply {
        if !self.seen_ready {
            return CommandReply::text(
                "Read All has not seen this session's login yet; restart Discord with it on.",
            );
        }

        match self.start(context.now) {
            0 => CommandReply::text("Nothing is unread."),
            1 => CommandReply::text("Marking 1 channel as read."),
            count => CommandReply::text(format!("Marking {count} channels as read.")),
        }
    }

    fn on_action(&mut self, context: HookContext<'_>, action: &str) -> Option<Value> {
        if action != READ_ALL_ACTION {
            return None;
        }

        if !self.seen_ready {
            return Some(json!({ "queued": 0, "logged_in": false }));
        }

        let queued = self.start(context.now);

        Some(json!({ "queued": queued, "logged_in": true }))
    }

    fn take_effects(&mut self) -> Vec<Effect> {
        std::mem::take(&mut self.effects)
    }

    fn on_background_fetched(
        &mut self,
        context: HookContext<'_>,
        fetched: &[Fetched],
    ) -> Vec<Dispatch> {
        for result in fetched {
            if let Settled::Accepted(acks) = self.outbox.settle(result, context.now) {
                for (channel, message) in acks {
                    self.mark_read(channel, message);
                }
            }
        }

        self.pump(context.now);

        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use vibecord_plugin_api::{FetchResponse, FetchTarget, Session};

    use super::*;
    use crate::testing::{NOW, context, head};

    fn session() -> Session {
        Session {
            user_id: Some(Snowflake(1)),
            ..Session::default()
        }
    }

    fn later(millis: i64) -> Timestamp {
        Timestamp::from_unix_millis(NOW.unix_millis + millis)
    }

    fn dispatch(plugin: &mut ReadAll, name: &str, data: Value) {
        dispatch_at(plugin, name, data, NOW);
    }

    fn dispatch_at(plugin: &mut ReadAll, name: &str, data: Value, now: Timestamp) {
        let session = session();

        plugin.on_dispatch(
            HookContext {
                session: &session,
                now,
            },
            &mut Dispatch::new(name, Some(1), data),
        );
    }

    fn command(plugin: &mut ReadAll) -> CommandReply {
        let session = session();

        plugin.on_chat_command(
            context(&session),
            &ChatInvocation {
                command: COMMAND,
                channel_id: Snowflake(5),
                guild_id: None,
                options: &[],
            },
        )
    }

    fn sent(plugin: &mut ReadAll) -> Vec<Fetch> {
        plugin
            .take_effects()
            .into_iter()
            .flat_map(|effect| match effect {
                Effect::Fetch(fetches) => fetches,
                _ => Vec::new(),
            })
            .collect()
    }

    fn answer(plugin: &mut ReadAll, fetch: &Fetch, status: u16, body: Value, now: Timestamp) {
        let session = session();

        plugin.on_background_fetched(
            HookContext {
                session: &session,
                now,
            },
            &[Fetched {
                fetch: fetch.clone(),
                result: Ok(FetchResponse {
                    status,
                    content_type: Some("application/json".into()),
                    body: serde_json::to_vec(&body).unwrap(),
                }),
            }],
        );
    }

    fn joined_at() -> (&'static str, Snowflake) {
        let text = "2026-01-01T00:00:00.000000+00:00";
        let moment = Timestamp::parse_iso8601(text).unwrap();

        (text, Snowflake::minted(moment, 0))
    }

    fn ready() -> Value {
        json!({
            "guilds": [{
                "id": "100",
                "channels": [
                    { "id": "10", "last_message_id": "50" },
                    { "id": "11", "last_message_id": "60" },
                    { "id": "12", "last_message_id": "70" },
                ],
                "threads": [{ "id": "13", "last_message_id": "80" }],
            }],
            "private_channels": [
                { "id": "20", "type": 1, "last_message_id": "90" },
                { "id": "21", "type": 1, "last_message_id": null },
            ],
            "read_state": { "entries": [
                { "id": "10", "last_message_id": "50" },
                { "id": "11", "last_message_id": "55" },
                { "id": "13", "last_message_id": "70", "read_state_type": 0 },
                { "id": "100", "read_state_type": 1, "last_message_id": "1" },
            ], "partial": false },
        })
    }

    fn many_unread(count: u64) -> Value {
        let mut many = ready();

        many["private_channels"] = (0..count)
            .map(|index| json!({ "id": (1_000 + index).to_string(), "type": 1, "last_message_id": "9" }))
            .collect();

        many
    }

    #[test]
    fn identify_drops_the_cached_versions_so_ready_comes_in_full() {
        let session = session();
        let mut plugin = ReadAll::default();
        let mut identify = GatewayCommand {
            op: Opcode::IDENTIFY,
            data: json!({
                "token": "t",
                "client_state": {
                    "api_code_version": 1,
                    "guild_versions": { "100": "1797085027619" },
                    "highest_last_message_id": "1581314521484624024",
                    "private_channels_version": "1581314440945598487",
                    "read_state_version": 2283957,
                    "user_guild_settings_version": 587,
                },
            }),
        };
        let mut bare = GatewayCommand {
            op: Opcode::IDENTIFY,
            data: json!({ "token": "t" }),
        };

        let flow = plugin.on_command(context(&session), &mut identify);

        plugin.on_command(context(&session), &mut bare);

        assert!(plugin.wants_command(Opcode::IDENTIFY));
        assert!(!plugin.wants_command(Opcode::HEARTBEAT));
        assert!(matches!(flow, SendFlow::Forward));
        assert_eq!(
            identify.data["client_state"],
            json!({
                "api_code_version": 1,
                "guild_versions": {},
                "highest_last_message_id": "0",
                "private_channels_version": "0",
                "read_state_version": 0,
                "user_guild_settings_version": 587,
            })
        );
        assert_eq!(bare.data, json!({ "token": "t" }));
    }

    #[test]
    fn a_channel_never_read_counts_from_the_join_when_read_states_are_complete() {
        let (text, joined) = joined_at();
        let before = Snowflake(joined.0 - 1);
        let after = Snowflake(joined.0 + 1);

        let ready = |partial: bool| {
            json!({
                "guilds": [{
                    "id": "100",
                    "joined_at": text,
                    "channels": [
                        { "id": "10", "last_message_id": before.json() },
                        { "id": "11", "last_message_id": after.json() },
                    ],
                }],
                "read_state": { "entries": [], "partial": partial },
            })
        };
        let mut complete = ReadAll::default();
        let mut partial = ReadAll::default();

        dispatch(&mut complete, "READY", ready(false));
        dispatch(&mut partial, "READY", ready(true));

        assert_eq!(complete.unread(), vec![(Snowflake(11), after)]);
        assert!(partial.unread().is_empty());
    }

    #[test]
    fn channels_learned_after_login_count_from_their_servers_join() {
        let (text, joined) = joined_at();
        let after = |offset: u64| Snowflake(joined.0 + offset);
        let mut plugin = ReadAll::default();

        dispatch(
            &mut plugin,
            "READY",
            json!({
                "guilds": [{ "id": "100", "joined_at": text, "channels": [] }],
                "read_state": { "entries": [], "partial": false },
            }),
        );
        dispatch(
            &mut plugin,
            "CHANNEL_CREATE",
            json!({ "id": "30", "guild_id": "100", "type": 0, "last_message_id": null }),
        );
        dispatch(
            &mut plugin,
            "MESSAGE_CREATE",
            json!({ "id": after(1).json(), "channel_id": "30", "guild_id": "100", "author": { "id": "2" } }),
        );
        dispatch(
            &mut plugin,
            "THREAD_CREATE",
            json!({ "id": "31", "guild_id": "100", "last_message_id": after(2).json() }),
        );
        dispatch(
            &mut plugin,
            "MESSAGE_CREATE",
            json!({ "id": after(3).json(), "channel_id": "32", "guild_id": "100", "author": { "id": "2" } }),
        );
        dispatch(
            &mut plugin,
            "CHANNEL_UNREAD_UPDATE",
            json!({ "guild_id": "100", "channel_unread_updates": [
                { "id": "33", "last_message_id": after(4).json() },
            ] }),
        );
        dispatch(
            &mut plugin,
            "MESSAGE_CREATE",
            json!({ "id": after(5).json(), "channel_id": "34", "guild_id": "999", "author": { "id": "2" } }),
        );

        assert_eq!(
            plugin.unread(),
            vec![
                (Snowflake(30), after(1)),
                (Snowflake(31), after(2)),
                (Snowflake(32), after(3)),
                (Snowflake(33), after(4)),
            ]
        );
    }

    #[test]
    fn leaving_a_server_forgets_its_channels_but_an_outage_does_not() {
        let (text, joined) = joined_at();
        let last = Snowflake(joined.0 + 1);
        let mut plugin = ReadAll::default();

        dispatch(
            &mut plugin,
            "READY",
            json!({
                "guilds": [
                    { "id": "100", "joined_at": text, "channels": [{ "id": "10", "last_message_id": last.json() }] },
                    { "id": "200", "joined_at": text, "channels": [{ "id": "20", "last_message_id": last.json() }] },
                ],
                "read_state": { "entries": [], "partial": false },
            }),
        );
        dispatch(
            &mut plugin,
            "GUILD_DELETE",
            json!({ "id": "100", "unavailable": true }),
        );
        dispatch(&mut plugin, "GUILD_DELETE", json!({ "id": "200" }));

        assert_eq!(plugin.unread(), vec![(Snowflake(10), last)]);
    }

    #[test]
    fn marking_a_message_unread_moves_the_read_mark_back() {
        let session = session();
        let mut plugin = ReadAll::default();
        let mut own_ack = head(Method::POST, "/api/v9/channels/12/messages/65/ack");

        dispatch(&mut plugin, "READY", ready());
        dispatch(
            &mut plugin,
            "MESSAGE_ACK",
            json!({ "channel_id": "10", "message_id": "45", "version": 2 }),
        );

        assert!(plugin.wants_request_target(&own_ack));
        assert!(!plugin.wants_request_target(&head(Method::POST, "/api/v9/channels/12/messages")));

        plugin.on_request_target(context(&session), &mut own_ack);

        assert_eq!(
            plugin.unread(),
            vec![
                (Snowflake(10), Snowflake(50)),
                (Snowflake(11), Snowflake(60)),
                (Snowflake(12), Snowflake(70)),
                (Snowflake(13), Snowflake(80)),
                (Snowflake(20), Snowflake(90)),
            ]
        );
    }

    #[test]
    fn the_button_queues_the_acks_in_the_background() {
        let session = session();
        let mut plugin = ReadAll::default();

        let before = plugin.on_action(context(&session), READ_ALL_ACTION);

        dispatch(&mut plugin, "READY", ready());

        let answer = plugin.on_action(context(&session), READ_ALL_ACTION);
        let fetches = sent(&mut plugin);

        assert_eq!(before, Some(json!({ "queued": 0, "logged_in": false })));
        assert_eq!(answer, Some(json!({ "queued": 3, "logged_in": true })));
        assert_eq!(fetches.len(), 1);
        assert_eq!(
            fetches[0].target,
            FetchTarget::Discord {
                route: "/read-states/ack-bulk".into()
            }
        );
        assert_eq!(
            acked_in(&fetches[0]),
            vec![
                (Snowflake(11), Snowflake(60)),
                (Snowflake(13), Snowflake(80)),
                (Snowflake(20), Snowflake(90)),
            ]
        );
        assert_eq!(
            fetches[0].body.as_ref().unwrap()["read_states"][0],
            json!({ "channel_id": "11", "message_id": "60", "read_state_type": 0 })
        );
        assert!(plugin.take_effects().is_empty());
        assert_eq!(plugin.on_action(context(&session), "other"), None);
    }

    #[test]
    fn chunks_go_one_at_a_time_and_wait_out_a_rate_limit() {
        let session = session();
        let mut plugin = ReadAll::default();

        dispatch(&mut plugin, "READY", many_unread(150));

        let reply = command(&mut plugin);
        let first = sent(&mut plugin);

        assert_eq!(reply.content, "Marking 152 channels as read.");
        assert!(reply.fetches.is_empty());
        assert_eq!(first.len(), 1);
        assert_eq!(acked_in(&first[0]).len(), 100);
        assert!(plugin.wants_command(Opcode::HEARTBEAT));

        dispatch_at(&mut plugin, "MESSAGE_CREATE", json!({}), later(1_000));

        assert!(sent(&mut plugin).is_empty());

        answer(
            &mut plugin,
            &first[0],
            429,
            json!({ "message": "You are being rate limited.", "retry_after": 2.5, "global": false }),
            later(1_000),
        );

        assert!(sent(&mut plugin).is_empty());

        dispatch_at(&mut plugin, "MESSAGE_CREATE", json!({}), later(3_000));

        assert!(sent(&mut plugin).is_empty());

        let mut heartbeat = GatewayCommand {
            op: Opcode::HEARTBEAT,
            data: json!(7),
        };

        plugin.on_command(
            HookContext {
                session: &session,
                now: later(3_500),
            },
            &mut heartbeat,
        );

        let again = sent(&mut plugin);

        assert_eq!(acked_in(&again[0]), acked_in(&first[0]));

        answer(&mut plugin, &again[0], 204, Value::Null, later(4_000));

        let second = sent(&mut plugin);

        assert_eq!(acked_in(&second[0]).len(), 52);
        assert_eq!(plugin.unread().len(), 52);

        answer(&mut plugin, &second[0], 204, Value::Null, later(4_500));

        assert!(sent(&mut plugin).is_empty());
        assert!(plugin.unread().is_empty());
        assert!(!plugin.wants_command(Opcode::HEARTBEAT));
    }

    #[test]
    fn a_refused_chunk_is_halved_until_the_bad_channel_stands_alone() {
        let mut plugin = ReadAll::default();
        let bad = Snowflake(1_002);

        dispatch(&mut plugin, "READY", many_unread(4));
        command(&mut plugin);

        let mut refusals = 0;

        while let Some(fetch) = sent(&mut plugin).pop() {
            let status = if acked_in(&fetch).iter().any(|(channel, _)| *channel == bad) {
                refusals += 1;
                403
            } else {
                204
            };

            answer(&mut plugin, &fetch, status, json!({}), NOW);
        }

        assert_eq!(plugin.unread(), vec![(bad, Snowflake(9))]);
        assert_eq!(refusals, 4);
        assert!(plugin.outbox.is_idle());
    }

    #[test]
    fn a_chunk_that_keeps_failing_is_given_up() {
        let mut plugin = ReadAll::default();

        dispatch(&mut plugin, "READY", many_unread(0));
        command(&mut plugin);

        for attempt in 0..ATTEMPTS_PER_CHUNK {
            let now = later(i64::from(attempt) * LONGEST_RETRY_MILLIS);

            dispatch_at(&mut plugin, "MESSAGE_CREATE", json!({}), now);

            let fetch = sent(&mut plugin).pop().unwrap();

            answer(&mut plugin, &fetch, 502, json!({}), now);
        }

        assert!(plugin.outbox.is_idle());
        assert_eq!(plugin.unread().len(), 2);
    }

    #[test]
    fn live_events_move_the_marks() {
        let mut plugin = ReadAll::default();

        dispatch(&mut plugin, "READY", ready());
        dispatch(
            &mut plugin,
            "MESSAGE_ACK",
            json!({ "channel_id": "11", "message_id": "60" }),
        );
        dispatch(
            &mut plugin,
            "MESSAGE_CREATE",
            json!({ "id": "95", "channel_id": "20", "author": { "id": "1" } }),
        );
        dispatch(
            &mut plugin,
            "MESSAGE_CREATE",
            json!({ "id": "96", "channel_id": "10", "guild_id": "100", "author": { "id": "2" } }),
        );
        dispatch(&mut plugin, "THREAD_DELETE", json!({ "id": "13" }));

        assert_eq!(plugin.unread(), vec![(Snowflake(10), Snowflake(96))]);
    }

    #[test]
    fn it_waits_for_a_login_and_says_when_all_is_read() {
        let mut plugin = ReadAll::default();

        assert!(
            command(&mut plugin)
                .content
                .starts_with("Read All has not seen")
        );

        dispatch(
            &mut plugin,
            "READY",
            json!({ "guilds": [], "private_channels": [] }),
        );

        assert_eq!(command(&mut plugin).content, "Nothing is unread.");
        assert!(sent(&mut plugin).is_empty());
    }
}
