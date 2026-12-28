use std::collections::HashMap;

use serde_json::Value;
use vibecord_plugin_api::{Dispatch, Snowflake};

pub const WATCHED: &[&str] = &[
    "READY",
    "READY_SUPPLEMENTAL",
    "GUILD_CREATE",
    "GUILD_DELETE",
    "CALL_CREATE",
    "CALL_DELETE",
    "VOICE_STATE_UPDATE",
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VoiceState {
    pub channel: Snowflake,
    pub guild: Option<Snowflake>,
    pub session: Option<String>,
    pub server_mute: bool,
    pub server_deaf: bool,
    pub self_mute: bool,
    pub self_deaf: bool,
    pub streaming: bool,
    pub video: bool,
}

impl VoiceState {
    fn read(data: &Value, channel: Snowflake, guild: Option<Snowflake>) -> Self {
        let flag = |key: &str| data.get(key).and_then(Value::as_bool).unwrap_or(false);

        Self {
            channel,
            guild: Snowflake::field(data, "guild_id").or(guild),
            session: data
                .get("session_id")
                .and_then(Value::as_str)
                .map(str::to_owned),
            server_mute: flag("mute"),
            server_deaf: flag("deaf"),
            self_mute: flag("self_mute"),
            self_deaf: flag("self_deaf"),
            streaming: flag("self_stream"),
            video: flag("self_video"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Change {
    pub user: Snowflake,
    pub before: Option<VoiceState>,
    pub after: Option<VoiceState>,
}

#[derive(Default)]
pub struct VoiceRooms {
    states: HashMap<Snowflake, VoiceState>,
}

fn list<'a>(object: &'a Value, key: &str) -> impl Iterator<Item = &'a Value> {
    object
        .get(key)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
}

fn user_of(state: &Value) -> Option<Snowflake> {
    Snowflake::field(state, "user_id").or_else(|| {
        state
            .get("member")?
            .get("user")
            .and_then(|user| Snowflake::field(user, "id"))
    })
}

impl VoiceRooms {
    pub fn state_of(&self, user: Snowflake) -> Option<&VoiceState> {
        self.states.get(&user)
    }

    pub fn channel_of(&self, user: Snowflake) -> Option<Snowflake> {
        self.state_of(user).map(|state| state.channel)
    }

    pub fn members(&self, channel: Snowflake) -> Vec<Snowflake> {
        let mut members: Vec<Snowflake> = self
            .states
            .iter()
            .filter(|(_, state)| state.channel == channel)
            .map(|(user, _)| *user)
            .collect();

        members.sort_unstable();
        members
    }

    fn snapshot(&mut self, object: &Value, channel: Option<Snowflake>, guild: Option<Snowflake>) {
        for data in list(object, "voice_states") {
            if let Some(user) = user_of(data)
                && let Some(channel) = Snowflake::field(data, "channel_id").or(channel)
            {
                self.states
                    .insert(user, VoiceState::read(data, channel, guild));
            }
        }
    }

    fn guilds(&mut self, data: &Value) {
        for guild in list(data, "guilds") {
            self.snapshot(guild, None, Snowflake::field(guild, "id"));
        }
    }

    fn update(&mut self, data: &Value) -> Option<Change> {
        let user = user_of(data)?;
        let guild = Snowflake::field(data, "guild_id");

        let (before, after) = match Snowflake::field(data, "channel_id") {
            Some(channel) => {
                let state = VoiceState::read(data, channel, guild);

                (self.states.insert(user, state.clone()), Some(state))
            }

            None => {
                let held = self.states.get(&user)?;

                if guild.is_some() && held.guild != guild {
                    return None;
                }

                (self.states.remove(&user), None)
            }
        };

        Some(Change {
            user,
            before,
            after,
        })
    }

    pub fn observe(&mut self, event: &Dispatch) -> Option<Change> {
        let data = &event.data;

        match event.name.as_str() {
            "READY" => {
                self.states.clear();
                self.guilds(data);

                for channel in list(data, "private_channels") {
                    self.snapshot(channel, Snowflake::field(channel, "id"), None);
                }
            }

            "READY_SUPPLEMENTAL" => self.guilds(data),

            "GUILD_CREATE" => {
                if let Some(guild) = Snowflake::field(data, "id") {
                    self.states.retain(|_, state| state.guild != Some(guild));
                    self.snapshot(data, None, Some(guild));
                }
            }

            "GUILD_DELETE" => {
                if let Some(guild) = Snowflake::field(data, "id") {
                    self.states.retain(|_, state| state.guild != Some(guild));
                }
            }

            "CALL_CREATE" => self.snapshot(data, Snowflake::field(data, "channel_id"), None),

            "CALL_DELETE" => {
                if let Some(channel) = Snowflake::field(data, "channel_id") {
                    self.states.retain(|_, state| state.channel != channel);
                }
            }

            "VOICE_STATE_UPDATE" => return self.update(data),
            _ => {}
        }

        None
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn observe(rooms: &mut VoiceRooms, name: &str, data: Value) -> Option<Change> {
        rooms.observe(&Dispatch::new(name, None, data))
    }

    #[test]
    fn snapshots_calls_and_updates_say_who_is_where() {
        let mut rooms = VoiceRooms::default();

        observe(
            &mut rooms,
            "READY",
            json!({ "guilds": [{ "id": "1", "voice_states": [{ "user_id": "10", "channel_id": "100" }] }] }),
        );
        observe(
            &mut rooms,
            "READY_SUPPLEMENTAL",
            json!({ "guilds": [{ "id": "2", "voice_states": [{ "user_id": "11", "channel_id": "200" }] }] }),
        );
        observe(
            &mut rooms,
            "CALL_CREATE",
            json!({ "channel_id": "300", "voice_states": [{ "user_id": "12" }] }),
        );

        assert_eq!(rooms.channel_of(Snowflake(10)), Some(Snowflake(100)));
        assert_eq!(rooms.channel_of(Snowflake(11)), Some(Snowflake(200)));
        assert_eq!(rooms.members(Snowflake(300)), vec![Snowflake(12)]);

        observe(&mut rooms, "CALL_DELETE", json!({ "channel_id": "300" }));
        observe(&mut rooms, "GUILD_DELETE", json!({ "id": "2" }));

        assert!(rooms.members(Snowflake(300)).is_empty());
        assert_eq!(rooms.channel_of(Snowflake(11)), None);
    }

    #[test]
    fn a_leave_names_the_server_it_ends_and_malformed_updates_change_nothing() {
        let mut rooms = VoiceRooms::default();

        let joined = observe(
            &mut rooms,
            "VOICE_STATE_UPDATE",
            json!({ "user_id": "10", "guild_id": "2", "channel_id": "200" }),
        );
        let elsewhere = observe(
            &mut rooms,
            "VOICE_STATE_UPDATE",
            json!({ "user_id": "10", "guild_id": "1", "channel_id": null }),
        );
        let broken = observe(&mut rooms, "VOICE_STATE_UPDATE", json!([1]));

        assert!(joined.is_some_and(|change| change.before.is_none()));
        assert_eq!((elsewhere, broken), (None, None));
        assert_eq!(rooms.channel_of(Snowflake(10)), Some(Snowflake(200)));

        let left = observe(
            &mut rooms,
            "VOICE_STATE_UPDATE",
            json!({ "user_id": "10", "guild_id": "2", "channel_id": null }),
        );

        assert!(left.is_some_and(|change| change.after.is_none()));
        assert_eq!(rooms.channel_of(Snowflake(10)), None);
    }
}
