use std::{
    collections::{BTreeMap, BTreeSet},
    mem,
};

use http::Method;
use serde_json::Value;
use vibecord_plugin_api::{
    ChatCommand, ChatInvocation, ChatOption, ChatOptionKind, CommandReply, Dispatch, DispatchFlow,
    Effect, Fetch, Fetched, HookContext, Invocation, Notice, Plugin, PluginMeta, Snowflake,
};
use vibecord_surface::Surface;

use crate::{
    message_notice::{self, Names},
    target,
    voice_rooms::{self, Change, VoiceRooms},
};

const WAIT: &str = "wait-for-slot";
const STOP: &str = "stop-waiting";
const CHANNEL: &str = "channel";
const VOICE_CHANNEL: u64 = 2;
const STAGE_CHANNEL: u64 = 13;
const MAX_WATCHES: usize = 10;
const TITLE: &str = "A voice channel has room";
const UNSEEN: &str = "vibecord cannot see a channel with that id.";
const UNASKED: &str = "Discord could not be asked about that channel. Try again.";
const NOT_VOICE: &str = "That is not a voice channel.";

static META: PluginMeta = PluginMeta {
    id: "wait-for-slot",
    name: "Wait For Slot",
    description: "/wait-for-slot gives a desktop notice once a full voice channel has room, and \
                  /stop-waiting ends the wait. It never joins the channel for you.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[],
    chat_commands: &[
        ChatCommand {
            name: WAIT,
            description: "Tell me when a full voice channel has room",
            options: &[ChatOption {
                name: CHANNEL,
                description: "The voice channel's id, mention or link",
                kind: ChatOptionKind::Text,
                required: true,
            }],
        },
        ChatCommand {
            name: STOP,
            description: "Stop waiting for every voice channel",
            options: &[],
        },
    ],
    settings: &[],
};

struct Channel {
    guild: Snowflake,
    name: Option<String>,
    limit: u64,
}

impl Channel {
    fn read(data: &Value, guild: Option<Snowflake>) -> Option<Self> {
        let kind = data.get("type").and_then(Value::as_u64);

        if !matches!(kind, Some(VOICE_CHANNEL | STAGE_CHANNEL)) {
            return None;
        }

        let name = data.get("name").and_then(Value::as_str);
        let limit = data.get("user_limit").and_then(Value::as_u64);

        Some(Self {
            guild: guild.or_else(|| Snowflake::field(data, "guild_id"))?,
            name: name.map(str::to_owned),
            limit: limit.unwrap_or(0),
        })
    }

    fn has_room(&self, members: usize) -> bool {
        self.limit == 0 || u64::try_from(members).is_ok_and(|members| members < self.limit)
    }
}

fn guilds_of(data: &Value) -> impl Iterator<Item = &Value> {
    data.get("guilds")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
}

pub struct WaitForSlot {
    link_hosts: Vec<String>,
    rooms: VoiceRooms,
    names: Names,
    voices_known: BTreeSet<Snowflake>,
    watches: BTreeMap<Snowflake, Channel>,
    effects: Vec<Effect>,
}

impl WaitForSlot {
    pub fn new(surface: &Surface) -> Self {
        let link_hosts = std::iter::once(&surface.links.canonical)
            .chain(&surface.links.aliases)
            .cloned()
            .collect();

        Self {
            link_hosts,
            rooms: VoiceRooms::default(),
            names: Names::default(),
            voices_known: BTreeSet::new(),
            watches: BTreeMap::new(),
            effects: Vec::new(),
        }
    }

    fn linked_channel(&self, text: &str) -> Option<Snowflake> {
        let link = text.trim().trim_start_matches('<').trim_end_matches('>');
        let (host, path) = link.strip_prefix("https://")?.split_once('/')?;

        if !self
            .link_hosts
            .iter()
            .any(|known| known.eq_ignore_ascii_case(host))
        {
            return None;
        }

        path.strip_prefix("channels/")?
            .split(['/', '?'])
            .nth(1)?
            .parse()
            .ok()
    }

    fn refresh(&mut self, data: &Value, guild: Option<Snowflake>) {
        if let Some(id) = Snowflake::field(data, "id")
            && let Some(watch) = self.watches.get_mut(&id)
            && let Some(channel) = Channel::read(data, guild)
        {
            *watch = channel;
        }
    }

    fn learn_guild(&mut self, guild: &Value) {
        let id = Snowflake::field(guild, "id");

        if let Some(id) = id
            && guild.get("voice_states").is_some_and(Value::is_array)
        {
            self.voices_known.insert(id);
        }

        for pointer in ["/channels", "/partial_updates/channels"] {
            let channels = guild.pointer(pointer).and_then(Value::as_array);

            for channel in channels.into_iter().flatten() {
                self.refresh(channel, id);
            }
        }
    }

    fn check(&mut self, own: Option<Snowflake>, id: Snowflake) {
        let Some(channel) = self.watches.get(&id) else {
            return;
        };
        let members = self.rooms.members(id);

        if own.is_some_and(|own| members.contains(&own)) {
            self.watches.remove(&id);
            return;
        }

        if !self.voices_known.contains(&channel.guild) || !channel.has_room(members.len()) {
            return;
        }

        let name = match &channel.name {
            Some(name) => format!("#{name}"),
            None => "A voice channel".to_owned(),
        };
        let server = self
            .names
            .guild_name(channel.guild)
            .map(|server| format!(" in {server}"))
            .unwrap_or_default();

        self.watches.remove(&id);
        self.effects.push(Effect::Notify(Notice::new(
            TITLE,
            format!("{name}{server} has room now."),
        )));
    }

    fn check_all(&mut self, own: Option<Snowflake>) {
        let watched: Vec<Snowflake> = self.watches.keys().copied().collect();

        for id in watched {
            self.check(own, id);
        }
    }

    fn moved(&mut self, own: Option<Snowflake>, change: &Change) {
        let before = change.before.as_ref().map(|state| state.channel);
        let after = change.after.as_ref().map(|state| state.channel);

        if Some(change.user) == own
            && let Some(joined) = after
        {
            self.watches.remove(&joined);
        }

        if let Some(left) = before
            && before != after
        {
            self.check(own, left);
        }
    }

    fn forget_guild(&mut self, guild: Snowflake) {
        self.watches.retain(|_, watch| watch.guild != guild);
    }

    fn wait(&mut self, own: Option<Snowflake>, id: Snowflake, channel: Channel) -> String {
        let members = self.rooms.members(id);

        if own.is_some_and(|own| members.contains(&own)) {
            return format!("You are in <#{id}> already.");
        }

        if channel.limit == 0 {
            return format!("<#{id}> has no user limit, so you can join it now.");
        }

        if channel.has_room(members.len()) {
            return if self.voices_known.contains(&channel.guild) {
                format!(
                    "<#{id}> has room now ({} of {}).",
                    members.len(),
                    channel.limit
                )
            } else {
                format!("vibecord has not seen who is in <#{id}> yet. Try again later.")
            };
        }

        if !self.watches.contains_key(&id) && self.watches.len() >= MAX_WATCHES {
            return format!(
                "vibecord waits for at most {MAX_WATCHES} channels. /{STOP} ends the waits."
            );
        }

        let server = self
            .names
            .guild_name(channel.guild)
            .map(|server| format!(" in {server}"))
            .unwrap_or_default();

        self.watches.insert(id, channel);

        format!(
            "<#{id}>{server} is full. You will get one notice when it has room; vibecord does not \
             join it for you."
        )
    }

    fn stop(&mut self) -> String {
        let stopped = mem::take(&mut self.watches).len();

        match stopped {
            0 => "vibecord was not waiting for any channel.".to_owned(),
            1 => "Stopped waiting for 1 channel.".to_owned(),
            _ => format!("Stopped waiting for {stopped} channels."),
        }
    }
}

impl Plugin for WaitForSlot {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn take_effects(&mut self) -> Vec<Effect> {
        mem::take(&mut self.effects)
    }

    fn wants_dispatch(&self, name: &str) -> bool {
        voice_rooms::WATCHED.contains(&name)
            || message_notice::NAME_EVENTS.contains(&name)
            || name == "CHANNEL_DELETE"
    }

    fn on_dispatch(&mut self, context: HookContext<'_>, event: &mut Dispatch) -> DispatchFlow {
        let own = context.session.user_id;
        let change = self.rooms.observe(event);
        let data = &event.data;

        self.names.observe(event);

        match event.name.as_str() {
            "READY" => {
                let listed: BTreeSet<Snowflake> = guilds_of(data)
                    .filter_map(|guild| Snowflake::field(guild, "id"))
                    .collect();

                self.watches
                    .retain(|_, watch| listed.contains(&watch.guild));
                self.voices_known.clear();

                for guild in guilds_of(data) {
                    self.learn_guild(guild);
                }
            }

            "READY_SUPPLEMENTAL" => {
                for guild in guilds_of(data) {
                    self.learn_guild(guild);
                }

                self.check_all(own);
            }

            "GUILD_CREATE" => {
                if let Some(guild) = Snowflake::field(data, "id") {
                    self.voices_known.remove(&guild);
                }

                self.learn_guild(data);
                self.check_all(own);
            }

            "GUILD_DELETE" => {
                let outage = data.get("unavailable").and_then(Value::as_bool) == Some(true);

                if let Some(guild) = Snowflake::field(data, "id") {
                    self.voices_known.remove(&guild);

                    if !outage {
                        self.forget_guild(guild);
                    }
                }
            }

            "CHANNEL_CREATE" | "CHANNEL_UPDATE" => {
                self.refresh(data, None);

                if let Some(id) = Snowflake::field(data, "id") {
                    self.check(own, id);
                }
            }

            "CHANNEL_DELETE" => {
                if let Some(id) = Snowflake::field(data, "id") {
                    self.watches.remove(&id);
                }
            }

            _ => {
                if let Some(change) = change {
                    self.moved(own, &change);
                }
            }
        }

        DispatchFlow::Forward
    }

    fn on_chat_command(
        &mut self,
        _context: HookContext<'_>,
        invocation: &ChatInvocation<'_>,
    ) -> CommandReply {
        if invocation.command == STOP {
            return CommandReply::text(self.stop());
        }

        let channel = invocation
            .text(CHANNEL)
            .and_then(|text| target::channel_id(text).or_else(|| self.linked_channel(text)));

        match channel {
            Some(id) => CommandReply::fetching(vec![
                Fetch::discord(Method::GET, format!("/channels/{id}")).tagged(id.to_string()),
            ]),
            None => CommandReply::text("Give the voice channel's id, mention or link."),
        }
    }

    fn on_fetched(
        &mut self,
        context: HookContext<'_>,
        _invocation: Invocation<'_>,
        fetched: &[Fetched],
    ) -> CommandReply {
        let Some((id, outcome)) = fetched
            .first()
            .and_then(|outcome| Some((outcome.fetch.tag.parse().ok()?, outcome)))
        else {
            return CommandReply::text(UNASKED);
        };

        if let Some(response) = outcome.response()
            && matches!(response.status, 403 | 404)
        {
            return CommandReply::text(UNSEEN);
        }

        let Some(data) = outcome.success_json() else {
            return CommandReply::text(UNASKED);
        };

        match Channel::read(&data, None) {
            Some(channel) => CommandReply::text(self.wait(context.session.user_id, id, channel)),
            None => CommandReply::text(NOT_VOICE),
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use vibecord_plugin_api::{FetchError, FetchResponse, FetchTarget, Session};

    use super::*;
    use crate::testing::{context, fetched, notices};

    fn session() -> Session {
        Session {
            user_id: Some(Snowflake(1)),
            ..Session::default()
        }
    }

    fn event(plugin: &mut WaitForSlot, name: &str, data: Value) {
        assert!(plugin.wants_dispatch(name));

        plugin.on_dispatch(context(&session()), &mut Dispatch::new(name, None, data));
    }

    fn voice(plugin: &mut WaitForSlot, user: u64, channel: Option<u64>) {
        event(
            plugin,
            "VOICE_STATE_UPDATE",
            json!({
                "user_id": user.to_string(),
                "guild_id": "7",
                "channel_id": channel.map(|channel| channel.to_string()),
            }),
        );
    }

    fn channel(id: u64, limit: u64) -> Value {
        json!({
            "id": id.to_string(),
            "guild_id": "7",
            "type": 2,
            "name": format!("room-{id}"),
            "user_limit": limit,
        })
    }

    fn partial_ready(plugin: &mut WaitForSlot) {
        event(
            plugin,
            "READY",
            json!({ "guilds": [{ "id": "7", "data_mode": "partial" }] }),
        );
    }

    fn supplemental(plugin: &mut WaitForSlot, members: &[u64]) {
        let states: Vec<Value> = members
            .iter()
            .map(|user| json!({ "user_id": user.to_string(), "channel_id": "200" }))
            .collect();

        event(
            plugin,
            "READY_SUPPLEMENTAL",
            json!({ "guilds": [{ "id": "7", "voice_states": states }] }),
        );
    }

    fn connected(members: &[u64]) -> WaitForSlot {
        let mut plugin = WaitForSlot::new(&Surface::default());

        partial_ready(&mut plugin);
        supplemental(&mut plugin, members);

        plugin
    }

    fn name_the_server(plugin: &mut WaitForSlot) {
        event(plugin, "GUILD_UPDATE", json!({ "id": "7", "name": "Den" }));
    }

    fn command(plugin: &mut WaitForSlot, name: &str, value: Option<&str>) -> CommandReply {
        let options: Vec<(String, Value)> = value
            .map(|value| (CHANNEL.to_owned(), json!(value)))
            .into_iter()
            .collect();
        let invocation = ChatInvocation {
            command: name,
            channel_id: Snowflake(5),
            guild_id: Some(Snowflake(7)),
            options: &options,
        };

        plugin.on_chat_command(context(&session()), &invocation)
    }

    fn asked(plugin: &mut WaitForSlot, value: &str) -> Fetch {
        let mut fetches = command(plugin, WAIT, Some(value)).fetches;

        assert_eq!(fetches.len(), 1);
        fetches.remove(0)
    }

    fn answered(plugin: &mut WaitForSlot, answer: Fetched) -> String {
        let invocation = ChatInvocation {
            command: WAIT,
            channel_id: Snowflake(5),
            guild_id: Some(Snowflake(7)),
            options: &[],
        };

        plugin
            .on_fetched(context(&session()), Invocation::Chat(invocation), &[answer])
            .content
    }

    fn wait_for(plugin: &mut WaitForSlot, body: Value) -> String {
        let id = body["id"].as_str().unwrap_or_default().to_owned();
        let fetch = asked(plugin, &id);
        let answer = Fetched {
            fetch,
            result: Ok(FetchResponse {
                status: 200,
                content_type: None,
                body: body.to_string().into_bytes(),
            }),
        };

        answered(plugin, answer)
    }

    #[test]
    fn ids_mentions_and_links_are_asked_of_discord() {
        let mut plugin = connected(&[]);

        for value in [
            "200",
            "<#200>",
            "https://discord.com/channels/7/200",
            "<https://PTB.discord.com/channels/7/200>",
        ] {
            let fetch = asked(&mut plugin, value);

            assert_eq!(
                fetch.target,
                FetchTarget::Discord {
                    route: "/channels/200".into()
                }
            );
        }

        for value in ["general", "https://example.com/channels/7/200"] {
            let reply = command(&mut plugin, WAIT, Some(value));

            assert!(reply.fetches.is_empty() && reply.content.contains("mention"));
        }
    }

    #[test]
    fn it_answers_at_once_when_there_is_nothing_to_wait_for() {
        let mut plugin = connected(&[2, 3]);
        let mut text = channel(600, 0);

        text["type"] = json!(0);

        assert!(wait_for(&mut plugin, channel(300, 0)).contains("no user limit"));
        assert!(wait_for(&mut plugin, channel(400, 5)).contains("has room now (0 of 5)"));
        assert_eq!(wait_for(&mut plugin, text), NOT_VOICE);

        voice(&mut plugin, 1, Some(400));

        assert!(wait_for(&mut plugin, channel(400, 5)).contains("already"));
        assert!(plugin.watches.is_empty());
        assert!(notices(&mut plugin).is_empty());
    }

    #[test]
    fn a_refusal_names_nothing_and_a_silence_says_so() {
        let mut plugin = connected(&[2]);

        for (status, expected) in [(403, UNSEEN), (404, UNSEEN), (500, UNASKED)] {
            let fetch = asked(&mut plugin, "200");

            assert_eq!(answered(&mut plugin, fetched(fetch, status)), expected);
        }

        let unanswered = Fetched {
            fetch: asked(&mut plugin, "200"),
            result: Err(FetchError::Connect {
                host: "discord.com".into(),
            }),
        };

        assert_eq!(answered(&mut plugin, unanswered), UNASKED);
        assert!(plugin.watches.is_empty());
    }

    #[test]
    fn one_notice_says_which_channel_and_server_have_room() {
        let mut plugin = connected(&[2, 3, 4]);

        name_the_server(&mut plugin);

        assert!(wait_for(&mut plugin, channel(200, 3)).starts_with("<#200> in Den is full"));

        voice(&mut plugin, 9, Some(200));
        voice(&mut plugin, 9, None);

        assert!(notices(&mut plugin).is_empty());

        voice(&mut plugin, 2, None);

        assert_eq!(
            notices(&mut plugin),
            vec![Notice::new(TITLE, "#room-200 in Den has room now.")]
        );

        voice(&mut plugin, 3, None);

        assert!(notices(&mut plugin).is_empty());
    }

    #[test]
    fn a_server_without_a_known_name_is_left_out() {
        let mut plugin = connected(&[2]);

        assert!(wait_for(&mut plugin, channel(200, 1)).starts_with("<#200> is full"));

        voice(&mut plugin, 2, None);

        assert_eq!(
            notices(&mut plugin),
            vec![Notice::new(TITLE, "#room-200 has room now.")]
        );
    }

    #[test]
    fn a_raised_or_removed_limit_is_room() {
        for limit in [3, 0] {
            let mut plugin = connected(&[2, 3]);

            wait_for(&mut plugin, channel(200, 2));
            event(&mut plugin, "CHANNEL_UPDATE", channel(200, 2));

            assert!(notices(&mut plugin).is_empty());

            event(&mut plugin, "CHANNEL_UPDATE", channel(200, limit));

            assert_eq!(notices(&mut plugin).len(), 1);
        }
    }

    #[test]
    fn a_deleted_channel_or_left_server_ends_the_wait_quietly() {
        let mut deleted = connected(&[2]);
        let mut left = connected(&[2]);
        let mut gone = connected(&[2]);
        let mut outage = connected(&[2]);

        for plugin in [&mut deleted, &mut left, &mut gone, &mut outage] {
            wait_for(plugin, channel(200, 1));
        }

        event(&mut deleted, "CHANNEL_DELETE", channel(200, 1));
        event(&mut left, "GUILD_DELETE", json!({ "id": "7" }));
        event(&mut gone, "READY", json!({ "guilds": [] }));
        event(
            &mut outage,
            "GUILD_DELETE",
            json!({ "id": "7", "unavailable": true }),
        );
        event(&mut outage, "CHANNEL_UPDATE", channel(200, 1));

        assert!(deleted.watches.is_empty() && left.watches.is_empty() && gone.watches.is_empty());
        assert_eq!(outage.watches.len(), 1);

        for plugin in [&mut deleted, &mut left, &mut gone, &mut outage] {
            assert!(notices(plugin).is_empty());
        }
    }

    #[test]
    fn a_wait_survives_a_partial_ready_and_notices_only_from_voice_states() {
        let mut still_full = connected(&[2]);
        let mut freed = connected(&[2]);
        let mut unlisted = connected(&[2]);

        for plugin in [&mut still_full, &mut freed, &mut unlisted] {
            wait_for(plugin, channel(200, 1));
            partial_ready(plugin);

            assert_eq!(plugin.watches.len(), 1);
            assert!(notices(plugin).is_empty());
        }

        supplemental(&mut still_full, &[2]);
        supplemental(&mut freed, &[]);
        event(&mut unlisted, "READY_SUPPLEMENTAL", json!({ "guilds": [] }));
        event(&mut unlisted, "CHANNEL_UPDATE", channel(200, 1));
        voice(&mut unlisted, 9, Some(200));
        voice(&mut unlisted, 9, None);

        assert!(notices(&mut still_full).is_empty());
        assert_eq!(notices(&mut freed).len(), 1);
        assert!(notices(&mut unlisted).is_empty());
        assert_eq!(unlisted.watches.len(), 1);
    }

    #[test]
    fn room_is_not_claimed_before_voice_states_arrive() {
        let mut plugin = WaitForSlot::new(&Surface::default());

        partial_ready(&mut plugin);

        assert!(wait_for(&mut plugin, channel(200, 2)).contains("has not seen who is in"));
        assert!(plugin.watches.is_empty());
    }

    #[test]
    fn joining_it_yourself_ends_the_wait() {
        let mut plugin = connected(&[2, 3]);

        wait_for(&mut plugin, channel(200, 2));
        voice(&mut plugin, 1, Some(200));
        voice(&mut plugin, 2, None);

        assert!(notices(&mut plugin).is_empty());
        assert!(plugin.watches.is_empty());
    }

    #[test]
    fn at_most_ten_channels_are_watched_and_stopping_ends_them() {
        let mut plugin = connected(&[]);

        for id in 300..311 {
            voice(&mut plugin, id, Some(id));
        }

        for id in 300..310 {
            assert!(wait_for(&mut plugin, channel(id, 1)).contains("is full"));
        }

        assert!(wait_for(&mut plugin, channel(310, 1)).contains("at most 10"));
        assert!(wait_for(&mut plugin, channel(300, 1)).contains("is full"));
        assert_eq!(
            command(&mut plugin, STOP, None).content,
            "Stopped waiting for 10 channels."
        );
        assert!(
            command(&mut plugin, STOP, None)
                .content
                .contains("was not waiting")
        );

        voice(&mut plugin, 300, None);

        assert!(notices(&mut plugin).is_empty());
    }
}
