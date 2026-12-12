use std::collections::HashMap;

use http::Method;
use serde_json::{Value, json};
use vibecord_plugin_api::{
    ChatCommand, ChatInvocation, CommandReply, Dispatch, DispatchFlow, Effect, Fetch, Fetched,
    HookContext, Invocation, Plugin, PluginMeta, Snowflake,
};

const COMMAND: &str = "read-all";
pub const READ_ALL_ACTION: &str = "read_all";
const ACK_BULK_ROUTE: &str = "/read-states/ack-bulk";
const CHUNK: usize = 100;
const CHANNEL_READ_STATE: u64 = 0;
const WATCHED: &[&str] = &[
    "READY",
    "GUILD_CREATE",
    "CHANNEL_CREATE",
    "THREAD_CREATE",
    "CHANNEL_DELETE",
    "THREAD_DELETE",
    "MESSAGE_CREATE",
    "MESSAGE_ACK",
    "CHANNEL_UNREAD_UPDATE",
];

static META: PluginMeta = PluginMeta {
    id: "read-all",
    name: "Read All",
    description: "Adds /read-all and a Read All button under Home in the server list (in-client layer), which mark every unread channel and DM as read. Needs a Discord restart after turning it on, since it learns read states at login.",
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
    private: bool,
}

impl Channel {
    fn unread(&self) -> Option<Snowflake> {
        let last = self.last_message?;

        match self.read_up_to {
            Some(read) if read >= last => None,
            Some(_) => Some(last),
            None if self.private => Some(last),
            None => None,
        }
    }
}

#[derive(Default)]
pub struct ReadAll {
    seen_ready: bool,
    channels: HashMap<Snowflake, Channel>,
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
    fn observe_channel(&mut self, channel: &Value, private: bool) {
        let Some(id) = Snowflake::field(channel, "id") else {
            return;
        };
        let entry = self.channels.entry(id).or_default();

        entry.private |= private;

        if let Some(last) = Snowflake::field(channel, "last_message_id") {
            entry.last_message = entry.last_message.max(Some(last));
        }
    }

    fn observe_guild(&mut self, guild: &Value) {
        for channel in array(guild, "channels").chain(array(guild, "threads")) {
            self.observe_channel(channel, false);
        }
    }

    fn mark_read(&mut self, channel: Snowflake, message: Snowflake) {
        let entry = self.channels.entry(channel).or_default();

        entry.read_up_to = entry.read_up_to.max(Some(message));
        entry.last_message = entry.last_message.max(Some(message));
    }

    fn observe_ready(&mut self, data: &Value) {
        self.channels.clear();
        self.seen_ready = true;

        for guild in array(data, "guilds") {
            self.observe_guild(guild);
        }

        for channel in array(data, "private_channels") {
            self.observe_channel(channel, true);
        }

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

    fn unread(&self) -> Vec<(Snowflake, Snowflake)> {
        let mut unread: Vec<(Snowflake, Snowflake)> = self
            .channels
            .iter()
            .filter_map(|(id, channel)| Some((*id, channel.unread()?)))
            .collect();

        unread.sort();
        unread
    }
}

impl ReadAll {
    fn ack_fetches(&self) -> Vec<Fetch> {
        self.unread()
            .chunks(CHUNK)
            .enumerate()
            .map(|(index, chunk)| {
                Fetch::discord(Method::POST, ACK_BULK_ROUTE)
                    .json(chunk_body(chunk))
                    .tagged(format!("chunk:{index}"))
            })
            .collect()
    }
}

fn chunk_body(chunk: &[(Snowflake, Snowflake)]) -> Value {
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

fn acked_in(fetch: &Fetch) -> Vec<(Snowflake, Snowflake)> {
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
            "CHANNEL_CREATE" | "THREAD_CREATE" => {
                let private = Snowflake::field(data, "guild_id").is_none();

                self.observe_channel(data, private);
            }
            "CHANNEL_DELETE" | "THREAD_DELETE" => {
                if let Some(id) = Snowflake::field(data, "id") {
                    self.channels.remove(&id);
                }
            }
            "MESSAGE_CREATE" => {
                if let (Some(channel), Some(message)) = (
                    Snowflake::field(data, "channel_id"),
                    Snowflake::field(data, "id"),
                ) {
                    let mine = data
                        .pointer("/author/id")
                        .and_then(Snowflake::from_json)
                        .is_some_and(|author| context.session.is_self(author));
                    let private = Snowflake::field(data, "guild_id").is_none();

                    if mine {
                        self.mark_read(channel, message);
                    } else {
                        let entry = self.channels.entry(channel).or_default();

                        entry.private |= private;
                        entry.last_message = entry.last_message.max(Some(message));
                    }
                }
            }
            "MESSAGE_ACK" => {
                if let (Some(channel), Some(message)) = (
                    Snowflake::field(data, "channel_id"),
                    Snowflake::field(data, "message_id"),
                ) {
                    self.mark_read(channel, message);
                }
            }
            "CHANNEL_UNREAD_UPDATE" => {
                for update in array(data, "channel_unread_updates") {
                    self.observe_channel(update, false);
                }
            }
            _ => {}
        }

        DispatchFlow::Forward
    }

    fn on_chat_command(
        &mut self,
        _context: HookContext<'_>,
        _invocation: &ChatInvocation<'_>,
    ) -> CommandReply {
        if !self.seen_ready {
            return CommandReply::text(
                "Read All has not seen this session's login yet; restart Discord with it on.",
            );
        }

        let fetches = self.ack_fetches();

        if fetches.is_empty() {
            return CommandReply::text("Nothing is unread.");
        }

        CommandReply::fetching(fetches)
    }

    fn on_action(&mut self, _context: HookContext<'_>, action: &str) -> Option<Value> {
        if action != READ_ALL_ACTION {
            return None;
        }

        if !self.seen_ready {
            return Some(json!({ "queued": 0, "logged_in": false }));
        }

        let fetches = self.ack_fetches();
        let queued = fetches.len();

        if queued > 0 {
            self.effects.push(Effect::Fetch(fetches));
        }

        Some(json!({ "queued": queued, "logged_in": true }))
    }

    fn take_effects(&mut self) -> Vec<Effect> {
        std::mem::take(&mut self.effects)
    }

    fn on_background_fetched(
        &mut self,
        _context: HookContext<'_>,
        fetched: &[Fetched],
    ) -> Vec<Dispatch> {
        for result in fetched {
            if matches!(&result.result, Ok(response) if response.is_success()) {
                for (channel, message) in acked_in(&result.fetch) {
                    self.mark_read(channel, message);
                }
            }
        }

        Vec::new()
    }

    fn on_fetched(
        &mut self,
        _context: HookContext<'_>,
        _invocation: Invocation<'_>,
        fetched: &[Fetched],
    ) -> CommandReply {
        let mut marked = 0;
        let mut refused = Vec::new();

        for result in fetched {
            let acked = acked_in(&result.fetch);

            match &result.result {
                Ok(response) if response.is_success() => {
                    marked += acked.len();

                    for (channel, message) in acked {
                        self.mark_read(channel, message);
                    }
                }
                Ok(response) => refused.push(format!("HTTP {}", response.status)),
                Err(error) => refused.push(error.to_string()),
            }
        }

        let plural = if marked == 1 { "" } else { "s" };
        let mut answer = format!("Marked {marked} channel{plural} as read.");

        if !refused.is_empty() {
            answer.push_str(&format!(
                " Discord refused {} of the requests ({}); run it again in a moment.",
                refused.len(),
                refused.join(", ")
            ));
        }

        CommandReply::text(answer)
    }
}

#[cfg(test)]
mod tests {
    use vibecord_plugin_api::{FetchResponse, FetchTarget, Session};

    use super::*;
    use crate::testing::context;

    fn session() -> Session {
        Session {
            user_id: Some(Snowflake(1)),
            ..Session::default()
        }
    }

    fn dispatch(plugin: &mut ReadAll, name: &str, data: Value) {
        let session = session();

        plugin.on_dispatch(context(&session), &mut Dispatch::new(name, Some(1), data));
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

    #[test]
    fn the_button_queues_the_acks_in_the_background() {
        let session = session();
        let mut plugin = ReadAll::default();

        let before = plugin.on_action(context(&session), READ_ALL_ACTION);

        dispatch(&mut plugin, "READY", ready());

        let answer = plugin.on_action(context(&session), READ_ALL_ACTION);
        let effects = plugin.take_effects();

        assert_eq!(before, Some(json!({ "queued": 0, "logged_in": false })));
        assert_eq!(answer, Some(json!({ "queued": 1, "logged_in": true })));
        assert!(matches!(&effects[..], [Effect::Fetch(fetches)] if fetches.len() == 1));
        assert!(plugin.take_effects().is_empty());
        assert_eq!(plugin.on_action(context(&session), "other"), None);
    }

    #[test]
    fn unread_channels_are_acked_in_one_request() {
        let mut plugin = ReadAll::default();

        dispatch(&mut plugin, "READY", ready());

        let reply = command(&mut plugin);

        assert_eq!(reply.fetches.len(), 1);
        assert_eq!(
            reply.fetches[0].target,
            FetchTarget::Discord {
                route: "/read-states/ack-bulk".into()
            }
        );
        assert_eq!(
            acked_in(&reply.fetches[0]),
            vec![
                (Snowflake(11), Snowflake(60)),
                (Snowflake(13), Snowflake(80)),
                (Snowflake(20), Snowflake(90)),
            ]
        );
        assert_eq!(
            reply.fetches[0].body.as_ref().unwrap()["read_states"][0],
            json!({ "channel_id": "11", "message_id": "60", "read_state_type": 0 })
        );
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
    fn the_answer_counts_what_discord_accepted() {
        let mut plugin = ReadAll::default();
        let mut many = ready();

        many["private_channels"] = (0..150)
            .map(|index| json!({ "id": (1_000 + index).to_string(), "type": 1, "last_message_id": "9" }))
            .collect();

        dispatch(&mut plugin, "READY", many);

        let fetches = command(&mut plugin).fetches;

        assert_eq!(fetches.len(), 2);

        let fetched = vec![
            Fetched {
                fetch: fetches[0].clone(),
                result: Ok(FetchResponse {
                    status: 204,
                    content_type: None,
                    body: Vec::new(),
                }),
            },
            Fetched {
                fetch: fetches[1].clone(),
                result: Ok(FetchResponse {
                    status: 429,
                    content_type: None,
                    body: Vec::new(),
                }),
            },
        ];
        let session = session();

        let reply = plugin.on_fetched(
            context(&session),
            Invocation::Chat(ChatInvocation {
                command: COMMAND,
                channel_id: Snowflake(5),
                guild_id: None,
                options: &[],
            }),
            &fetched,
        );

        assert_eq!(
            reply.content,
            "Marked 100 channels as read. Discord refused 1 of the requests (HTTP 429); run it again in a moment."
        );
        assert_eq!(plugin.unread().len(), 52);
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
    }
}
