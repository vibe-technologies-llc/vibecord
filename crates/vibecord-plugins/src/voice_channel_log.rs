use std::collections::{HashSet, VecDeque};

use serde_json::Value;
use vibecord_plugin_api::{
    ChatCommand, ChatInvocation, ChatOption, ChatOptionKind, CommandReply, Dispatch, DispatchFlow,
    HookContext, Plugin, PluginMeta, Snowflake, Timestamp, TimestampStyle,
};

use crate::{
    bounded::Bounded,
    target,
    voice_rooms::{self, Change, VoiceRooms, VoiceState},
};

const COMMAND: &str = "voice-log";
const CHANNEL: &str = "channel";
const SOUND: &str = "VOICE_CHANNEL_EFFECT_SEND";
const STREAM_STARTED: &str = "STREAM_CREATE";
const STREAM_ENDED: &str = "STREAM_DELETE";
const MAX_EVENTS: usize = 200;
const MAX_CHANNELS: usize = 100;
const REPLY_LIMIT: usize = 4000;

static META: PluginMeta = PluginMeta {
    id: "voice-channel-log",
    name: "Voice Channel Log",
    description: "Keeps who joined, left, muted, streamed or played a sound in each voice channel \
                  until Discord restarts, and lists it with /voice-log.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[],
    chat_commands: &[ChatCommand {
        name: COMMAND,
        description: "List what happened in a voice channel",
        options: &[ChatOption {
            name: CHANNEL,
            description: "The voice channel's id; yours, else this one, when left out",
            kind: ChatOptionKind::Text,
            required: false,
        }],
    }],
    settings: &[],
};

#[derive(Debug)]
struct Entry {
    at: Timestamp,
    user: Snowflake,
    what: String,
}

pub struct VoiceChannelLog {
    rooms: VoiceRooms,
    log: Bounded<Snowflake, VecDeque<Entry>>,
    streaming: HashSet<(Snowflake, Snowflake)>,
}

impl Default for VoiceChannelLog {
    fn default() -> Self {
        Self {
            rooms: VoiceRooms::default(),
            log: Bounded::new(MAX_CHANNELS),
            streaming: HashSet::new(),
        }
    }
}

fn toggled(before: &VoiceState, after: &VoiceState) -> Vec<&'static str> {
    [
        (before.self_mute, after.self_mute, "muted", "unmuted"),
        (before.self_deaf, after.self_deaf, "deafened", "undeafened"),
        (
            before.server_mute,
            after.server_mute,
            "was server muted",
            "was server unmuted",
        ),
        (
            before.server_deaf,
            after.server_deaf,
            "was server deafened",
            "was server undeafened",
        ),
        (
            before.video,
            after.video,
            "turned their camera on",
            "turned their camera off",
        ),
    ]
    .into_iter()
    .filter(|(was, is, ..)| was != is)
    .map(|(_, is, on, off)| if is { on } else { off })
    .collect()
}

fn stream_of(data: &Value) -> Option<(Snowflake, Snowflake)> {
    let key = data.get("stream_key")?.as_str()?;
    let mut parts = key.rsplit(':');

    let user = parts.next()?.parse().ok()?;
    let channel = parts.next()?.parse().ok()?;

    Some((channel, user))
}

impl VoiceChannelLog {
    fn record(&mut self, channel: Snowflake, user: Snowflake, at: Timestamp, what: String) {
        if !self.log.contains(&channel) {
            self.log.insert(channel, VecDeque::new());
        }

        if let Some(entries) = self.log.get_mut(&channel) {
            entries.push_back(Entry { at, user, what });

            while entries.len() > MAX_EVENTS {
                entries.pop_front();
            }
        }
    }

    fn stream(&mut self, channel: Snowflake, user: Snowflake, on: bool, at: Timestamp) {
        let changed = if on {
            self.streaming.insert((channel, user))
        } else {
            self.streaming.remove(&(channel, user))
        };

        if changed {
            let what = if on {
                "started streaming"
            } else {
                "stopped streaming"
            };

            self.record(channel, user, at, what.to_owned());
        }
    }

    fn changed(&mut self, change: Change, at: Timestamp) {
        let user = change.user;

        match (change.before, change.after) {
            (None, Some(after)) => {
                self.record(after.channel, user, at, "joined".to_owned());

                if after.streaming {
                    self.stream(after.channel, user, true, at);
                }
            }

            (Some(before), None) => {
                self.streaming.remove(&(before.channel, user));
                self.record(before.channel, user, at, "left".to_owned());
            }

            (Some(before), Some(after)) if before.channel != after.channel => {
                self.streaming.remove(&(before.channel, user));
                self.record(
                    before.channel,
                    user,
                    at,
                    format!("moved to <#{}>", after.channel),
                );
                self.record(
                    after.channel,
                    user,
                    at,
                    format!("moved here from <#{}>", before.channel),
                );

                if after.streaming {
                    self.stream(after.channel, user, true, at);
                }
            }

            (Some(before), Some(after)) => {
                for what in toggled(&before, &after) {
                    self.record(after.channel, user, at, what.to_owned());
                }

                if before.streaming != after.streaming {
                    self.stream(after.channel, user, after.streaming, at);
                }
            }

            (None, None) => {}
        }
    }

    fn sound(&mut self, data: &Value, at: Timestamp) {
        let (Some(channel), Some(user), Some(sound)) = (
            Snowflake::field(data, "channel_id"),
            Snowflake::field(data, "user_id"),
            Snowflake::field(data, "sound_id"),
        ) else {
            return;
        };

        self.record(channel, user, at, format!("played the sound `{sound}`"));
    }

    fn channel_asked(
        &self,
        context: HookContext<'_>,
        invocation: &ChatInvocation<'_>,
    ) -> Option<Snowflake> {
        match invocation
            .text(CHANNEL)
            .map(str::trim)
            .filter(|text| !text.is_empty())
        {
            Some(text) => target::channel_id(text),

            None => context
                .session
                .user_id
                .and_then(|own| self.rooms.channel_of(own))
                .or(Some(invocation.channel_id)),
        }
    }

    fn listing(&self, channel: Snowflake) -> String {
        let Some(entries) = self.log.get(&channel).filter(|entries| !entries.is_empty()) else {
            return format!("Nothing has happened in <#{channel}> since Discord started.");
        };

        let mut listing = format!("**Voice log of <#{channel}>**, newest first");

        let mut length = listing.chars().count();

        for entry in entries.iter().rev() {
            let line = format!(
                "\n{} <@{}> {}",
                entry.at.markdown(TimestampStyle::ShortTime),
                entry.user,
                entry.what
            );

            length += line.chars().count();

            if length > REPLY_LIMIT {
                break;
            }

            listing.push_str(&line);
        }

        listing
    }
}

impl Plugin for VoiceChannelLog {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn wants_dispatch(&self, name: &str) -> bool {
        voice_rooms::WATCHED.contains(&name)
            || [SOUND, STREAM_STARTED, STREAM_ENDED].contains(&name)
    }

    fn on_dispatch(&mut self, context: HookContext<'_>, event: &mut Dispatch) -> DispatchFlow {
        match event.name.as_str() {
            SOUND => self.sound(&event.data, context.now),

            STREAM_STARTED | STREAM_ENDED => {
                if let Some((channel, user)) = stream_of(&event.data) {
                    self.stream(channel, user, event.is(STREAM_STARTED), context.now);
                }
            }

            _ => {
                if event.is("READY") {
                    self.streaming.clear();
                }

                if let Some(change) = self.rooms.observe(event) {
                    self.changed(change, context.now);
                }
            }
        }

        DispatchFlow::Forward
    }

    fn on_chat_command(
        &mut self,
        context: HookContext<'_>,
        invocation: &ChatInvocation<'_>,
    ) -> CommandReply {
        match self.channel_asked(context, invocation) {
            Some(channel) => CommandReply::text(self.listing(channel)),
            None => CommandReply::text("Give the voice channel's id, such as 123456789."),
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use vibecord_plugin_api::Session;

    use super::*;
    use crate::testing::context;

    fn session() -> Session {
        Session {
            user_id: Some(Snowflake(1)),
            ..Session::default()
        }
    }

    fn event(plugin: &mut VoiceChannelLog, name: &str, data: Value) {
        assert!(plugin.wants_dispatch(name));

        plugin.on_dispatch(context(&session()), &mut Dispatch::new(name, None, data));
    }

    fn voice(plugin: &mut VoiceChannelLog, user: &str, channel: Value, extra: Value) {
        let mut state = json!({ "user_id": user, "guild_id": "7", "channel_id": channel });

        for (key, value) in extra.as_object().into_iter().flatten() {
            state[key] = value.clone();
        }

        event(plugin, "VOICE_STATE_UPDATE", state);
    }

    fn ask(plugin: &mut VoiceChannelLog, channel: Option<&str>) -> String {
        let options: Vec<(String, Value)> = channel
            .map(|channel| (CHANNEL.to_owned(), json!(channel)))
            .into_iter()
            .collect();

        plugin
            .on_chat_command(
                context(&session()),
                &ChatInvocation {
                    command: COMMAND,
                    channel_id: Snowflake(55),
                    guild_id: Some(Snowflake(7)),
                    options: &options,
                },
            )
            .content
    }

    fn events(listing: &str) -> Vec<&str> {
        listing
            .lines()
            .skip(1)
            .map(|line| line.split_once("> ").map_or(line, |(_, rest)| rest))
            .collect()
    }

    #[test]
    fn joins_toggles_streams_sounds_and_leaves_are_listed_newest_first() {
        let mut plugin = VoiceChannelLog::default();

        voice(&mut plugin, "1", json!("200"), json!({}));
        voice(&mut plugin, "2", json!("200"), json!({}));
        voice(
            &mut plugin,
            "2",
            json!("200"),
            json!({ "self_mute": true, "self_stream": true }),
        );
        event(
            &mut plugin,
            STREAM_STARTED,
            json!({ "stream_key": "guild:7:200:2" }),
        );
        event(
            &mut plugin,
            SOUND,
            json!({ "channel_id": "200", "user_id": "2", "sound_id": "9" }),
        );
        event(
            &mut plugin,
            SOUND,
            json!({ "channel_id": "200", "user_id": "2", "emoji": { "name": "x" } }),
        );
        voice(&mut plugin, "2", json!("300"), json!({}));

        let listing = ask(&mut plugin, None);

        assert!(listing.starts_with("**Voice log of <#200>**"));
        assert_eq!(
            events(&listing),
            vec![
                "<@2> moved to <#300>",
                "<@2> played the sound `9`",
                "<@2> started streaming",
                "<@2> muted",
                "<@2> joined",
                "<@1> joined",
            ]
        );
        assert_eq!(
            events(&ask(&mut plugin, Some("<#300>"))),
            vec!["<@2> moved here from <#200>"]
        );
    }

    #[test]
    fn snapshots_log_nothing_and_the_current_channel_is_the_fallback() {
        let mut plugin = VoiceChannelLog::default();

        event(
            &mut plugin,
            "GUILD_CREATE",
            json!({ "id": "7", "voice_states": [{ "user_id": "2", "channel_id": "55" }] }),
        );

        assert!(ask(&mut plugin, None).contains("Nothing has happened in <#55>"));
        assert!(ask(&mut plugin, Some("general")).contains("channel's id"));
    }

    #[test]
    fn the_log_and_the_reply_are_bounded() {
        let mut plugin = VoiceChannelLog::default();

        for round in 0..MAX_EVENTS {
            voice(
                &mut plugin,
                "123456789012345678",
                json!("200"),
                json!({ "self_mute": round % 2 == 0 }),
            );
        }

        let listing = ask(&mut plugin, Some("200"));

        assert_eq!(
            plugin.log.get(&Snowflake(200)).map(VecDeque::len),
            Some(MAX_EVENTS)
        );
        assert!(listing.chars().count() <= REPLY_LIMIT);
        assert!(listing.lines().last().unwrap().ends_with("muted"));
    }
}
