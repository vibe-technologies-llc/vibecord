use std::collections::HashMap;

use serde_json::{Value, json};
use vibecord_plugin_api::{Dispatch, Snowflake, Timestamp};

const NO_GUILD_SETTINGS_VERSION: i64 = -1;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Mute {
    until: Option<Timestamp>,
}

impl Mute {
    fn of(value: &Value) -> Option<Self> {
        (value.get("muted").and_then(Value::as_bool) == Some(true)).then(|| Self {
            until: value
                .pointer("/mute_config/end_time")
                .and_then(Value::as_str)
                .and_then(Timestamp::parse_iso8601),
        })
    }

    fn holds(self, now: Timestamp) -> bool {
        self.until.is_none_or(|until| until > now)
    }
}

#[derive(Default)]
struct GuildMutes {
    server: Option<Mute>,
    channels: HashMap<Snowflake, Mute>,
}

#[derive(Default)]
pub struct Mutes {
    guilds: HashMap<Option<Snowflake>, GuildMutes>,
    parents: HashMap<Snowflake, Snowflake>,
}

fn items(value: Option<&Value>) -> impl Iterator<Item = &Value> {
    value.and_then(Value::as_array).into_iter().flatten()
}

pub fn observes(name: &str) -> bool {
    matches!(
        name,
        "READY"
            | "USER_GUILD_SETTINGS_UPDATE"
            | "GUILD_CREATE"
            | "CHANNEL_CREATE"
            | "CHANNEL_UPDATE"
            | "THREAD_CREATE"
    )
}

pub fn ask_for_full_guild_settings(identify: &mut Value) {
    let Some(state) = identify
        .get_mut("client_state")
        .and_then(Value::as_object_mut)
    else {
        return;
    };

    if state.contains_key("user_guild_settings_version") {
        state.insert(
            "user_guild_settings_version".to_owned(),
            json!(NO_GUILD_SETTINGS_VERSION),
        );
    }

    if state.contains_key("guild_versions") {
        state.insert("guild_versions".to_owned(), json!({}));
    }
}

impl Mutes {
    pub fn observe(&mut self, event: &Dispatch) {
        let data = &event.data;

        match event.name.as_str() {
            "READY" => {
                self.parents.clear();
                self.observe_settings_list(data.get("user_guild_settings"));

                for guild in items(data.get("guilds")) {
                    self.observe_guild(guild);
                }
            }

            "USER_GUILD_SETTINGS_UPDATE" => self.observe_settings(data),
            "GUILD_CREATE" => self.observe_guild(data),
            "CHANNEL_CREATE" | "CHANNEL_UPDATE" | "THREAD_CREATE" => self.observe_channel(data),
            _ => {}
        }
    }

    fn observe_settings_list(&mut self, settings: Option<&Value>) {
        let Some(settings) = settings else {
            return;
        };

        let partial = settings.get("partial").and_then(Value::as_bool) == Some(true);
        let entries = settings.get("entries").unwrap_or(settings);

        if !partial {
            self.guilds.clear();
        }

        for entry in items(Some(entries)) {
            self.observe_settings(entry);
        }
    }

    fn observe_settings(&mut self, entry: &Value) {
        if !entry.is_object() {
            return;
        }

        let guild = Snowflake::field(entry, "guild_id");
        let channels = items(entry.get("channel_overrides"))
            .filter_map(|channel| {
                Some((Snowflake::field(channel, "channel_id")?, Mute::of(channel)?))
            })
            .collect();

        self.guilds.insert(
            guild,
            GuildMutes {
                server: Mute::of(entry),
                channels,
            },
        );
    }

    fn observe_guild(&mut self, guild: &Value) {
        for channel in items(guild.get("channels")).chain(items(guild.get("threads"))) {
            self.observe_channel(channel);
        }
    }

    fn observe_channel(&mut self, channel: &Value) {
        let Some(id) = Snowflake::field(channel, "id") else {
            return;
        };

        match Snowflake::field(channel, "parent_id") {
            Some(parent) => {
                self.parents.insert(id, parent);
            }

            None => {
                self.parents.remove(&id);
            }
        }
    }

    pub fn lineage(&self, channel: Snowflake) -> impl Iterator<Item = Snowflake> {
        let parent = self.parents.get(&channel).copied();
        let grandparent = parent.and_then(|parent| self.parents.get(&parent).copied());

        [Some(channel), parent, grandparent].into_iter().flatten()
    }

    pub fn is_muted(
        &self,
        channel: Option<Snowflake>,
        guild: Option<Snowflake>,
        now: Timestamp,
    ) -> bool {
        let Some(mutes) = self.guilds.get(&guild) else {
            return false;
        };

        mutes.server.is_some_and(|mute| mute.holds(now))
            || channel.is_some_and(|channel| {
                self.lineage(channel).any(|channel| {
                    mutes
                        .channels
                        .get(&channel)
                        .is_some_and(|mute| mute.holds(now))
                })
            })
    }
}
