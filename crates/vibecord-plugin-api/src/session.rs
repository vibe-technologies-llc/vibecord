use std::collections::{HashMap, HashSet};

use serde_json::Value;

use crate::{Dispatch, Snowflake};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PremiumType {
    #[default]
    None,
    Classic,
    Nitro,
    Basic,
    Unknown(u64),
}

impl PremiumType {
    pub fn from_code(code: u64) -> Self {
        match code {
            0 => Self::None,
            1 => Self::Classic,
            2 => Self::Nitro,
            3 => Self::Basic,
            other => Self::Unknown(other),
        }
    }

    pub fn has_global_emoji(self) -> bool {
        !matches!(self, Self::None)
    }
}

const BLOCKED_RELATIONSHIP: u64 = 2;

#[derive(Clone, Debug, Default)]
pub struct Session {
    pub gateway_session: Option<String>,
    pub user_id: Option<Snowflake>,
    pub user: Option<Value>,
    pub premium: PremiumType,
    pub user_flags: u64,
    pub blocked_users: HashSet<Snowflake>,
    pub ignored_users: HashSet<Snowflake>,
    pub channel_guilds: HashMap<Snowflake, Snowflake>,
    pub emoji_guilds: HashMap<Snowflake, Snowflake>,
    pub sticker_guilds: HashMap<Snowflake, Snowflake>,
}

impl Session {
    pub const OBSERVED_DISPATCHES: &'static [&'static str] = &[
        "READY",
        "USER_UPDATE",
        "GUILD_CREATE",
        "GUILD_DELETE",
        "CHANNEL_CREATE",
        "THREAD_CREATE",
        "CHANNEL_DELETE",
        "GUILD_EMOJIS_UPDATE",
        "GUILD_STICKERS_UPDATE",
        "RELATIONSHIP_ADD",
        "RELATIONSHIP_UPDATE",
        "RELATIONSHIP_REMOVE",
    ];

    pub fn observes(name: &str) -> bool {
        Self::OBSERVED_DISPATCHES.contains(&name)
    }

    pub fn guild_of_channel(&self, channel: Snowflake) -> Option<Snowflake> {
        self.channel_guilds.get(&channel).copied()
    }

    pub fn is_self(&self, user: Snowflake) -> bool {
        self.user_id == Some(user)
    }

    pub fn observe(&mut self, event: &Dispatch) {
        let data = &event.data;

        match event.name.as_str() {
            "READY" => self.observe_ready(data),
            "USER_UPDATE" => self.observe_user(data),
            "GUILD_CREATE" => self.observe_guild(data),
            "GUILD_DELETE" => self.forget_guild(data),
            "CHANNEL_CREATE" | "THREAD_CREATE" => self.observe_channel(data, None),

            "CHANNEL_DELETE" => {
                if let Some(channel) = Snowflake::field(data, "id") {
                    self.channel_guilds.remove(&channel);
                }
            }

            "GUILD_EMOJIS_UPDATE" => {
                if let Some(guild) = Snowflake::field(data, "guild_id") {
                    Self::replace_owned(&mut self.emoji_guilds, guild, data.get("emojis"));
                }
            }

            "GUILD_STICKERS_UPDATE" => {
                if let Some(guild) = Snowflake::field(data, "guild_id") {
                    Self::replace_owned(&mut self.sticker_guilds, guild, data.get("stickers"));
                }
            }

            "RELATIONSHIP_ADD" | "RELATIONSHIP_UPDATE" => self.observe_relationship(data),

            "RELATIONSHIP_REMOVE" => {
                if let Some(user) = Snowflake::field(data, "id") {
                    self.blocked_users.remove(&user);
                    self.ignored_users.remove(&user);
                }
            }

            _ => {}
        }
    }

    fn observe_ready(&mut self, data: &Value) {
        *self = Self {
            gateway_session: data
                .get("session_id")
                .and_then(Value::as_str)
                .map(str::to_owned),
            ..Self::default()
        };

        if let Some(user) = data.get("user") {
            self.observe_user(user);
        }

        for relationship in array(data.get("relationships")) {
            self.observe_relationship(relationship);
        }

        for guild in array(data.get("guilds")) {
            self.observe_guild(guild);
        }
    }

    fn observe_user(&mut self, user: &Value) {
        if let Some(id) = Snowflake::field(user, "id") {
            self.user_id = Some(id);
            self.user = Some(user.clone());
        }

        if let Some(code) = user.get("premium_type").and_then(Value::as_u64) {
            self.premium = PremiumType::from_code(code);
        }

        if let Some(flags) = user.get("flags").and_then(Value::as_u64) {
            self.user_flags = flags;
        }
    }

    fn observe_relationship(&mut self, relationship: &Value) {
        let Some(user) = Snowflake::field(relationship, "id") else {
            return;
        };

        if relationship.get("type").and_then(Value::as_u64) == Some(BLOCKED_RELATIONSHIP) {
            self.blocked_users.insert(user);
        } else {
            self.blocked_users.remove(&user);
        }

        if relationship.get("user_ignored").and_then(Value::as_bool) == Some(true) {
            self.ignored_users.insert(user);
        } else {
            self.ignored_users.remove(&user);
        }
    }

    fn observe_guild(&mut self, guild: &Value) {
        let Some(guild_id) = Snowflake::field(guild, "id") else {
            return;
        };

        for channel in array(guild.get("channels")).chain(array(guild.get("threads"))) {
            self.observe_channel(channel, Some(guild_id));
        }

        Self::extend_owned(&mut self.emoji_guilds, guild_id, guild.get("emojis"));
        Self::extend_owned(&mut self.sticker_guilds, guild_id, guild.get("stickers"));
    }

    fn forget_guild(&mut self, guild: &Value) {
        if guild.get("unavailable").and_then(Value::as_bool) == Some(true) {
            return;
        }

        if let Some(guild_id) = Snowflake::field(guild, "id") {
            self.channel_guilds.retain(|_, owner| *owner != guild_id);
            self.emoji_guilds.retain(|_, owner| *owner != guild_id);
            self.sticker_guilds.retain(|_, owner| *owner != guild_id);
        }
    }

    fn observe_channel(&mut self, channel: &Value, guild: Option<Snowflake>) {
        let Some(channel_id) = Snowflake::field(channel, "id") else {
            return;
        };

        if let Some(guild_id) = guild.or_else(|| Snowflake::field(channel, "guild_id")) {
            self.channel_guilds.insert(channel_id, guild_id);
        }
    }

    fn extend_owned(
        owners: &mut HashMap<Snowflake, Snowflake>,
        guild: Snowflake,
        items: Option<&Value>,
    ) {
        owners.extend(
            array(items)
                .filter_map(|item| Snowflake::field(item, "id"))
                .map(|id| (id, guild)),
        );
    }

    fn replace_owned(
        owners: &mut HashMap<Snowflake, Snowflake>,
        guild: Snowflake,
        items: Option<&Value>,
    ) {
        owners.retain(|_, owner| *owner != guild);
        Self::extend_owned(owners, guild, items);
    }
}

fn array(value: Option<&Value>) -> impl Iterator<Item = &Value> {
    value.and_then(Value::as_array).into_iter().flatten()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn ready() -> Dispatch {
        Dispatch::new(
            "READY",
            Some(1),
            json!({
                "user": { "id": "10", "premium_type": 0, "flags": 64 },
                "relationships": [
                    { "id": "20", "type": 2 },
                    { "id": "21", "type": 1, "user_ignored": true }
                ],
                "guilds": [{
                    "id": "100",
                    "channels": [{ "id": "1000" }, { "id": "1001" }],
                    "threads": [{ "id": "1002" }],
                    "emojis": [{ "id": "5000", "name": "pog" }],
                    "stickers": [{ "id": "6000" }]
                }]
            }),
        )
    }

    #[test]
    fn ready_populates_session() {
        let mut session = Session::default();

        session.observe(&ready());

        assert_eq!(session.user_id, Some(Snowflake(10)));
        assert_eq!(session.premium, PremiumType::None);
        assert_eq!(session.user_flags, 64);
        assert!(session.blocked_users.contains(&Snowflake(20)));
        assert!(!session.blocked_users.contains(&Snowflake(21)));
        assert!(session.ignored_users.contains(&Snowflake(21)));
        assert!(!session.ignored_users.contains(&Snowflake(20)));
        assert_eq!(
            session.guild_of_channel(Snowflake(1001)),
            Some(Snowflake(100))
        );
        assert_eq!(
            session.guild_of_channel(Snowflake(1002)),
            Some(Snowflake(100))
        );
        assert_eq!(
            session.emoji_guilds.get(&Snowflake(5000)),
            Some(&Snowflake(100))
        );
        assert_eq!(
            session.sticker_guilds.get(&Snowflake(6000)),
            Some(&Snowflake(100))
        );
    }

    #[test]
    fn incremental_events_update_session() {
        let mut session = Session::default();

        session.observe(&ready());

        session.observe(&Dispatch::new(
            "RELATIONSHIP_REMOVE",
            None,
            json!({ "id": "20", "type": 2 }),
        ));
        session.observe(&Dispatch::new(
            "RELATIONSHIP_ADD",
            None,
            json!({ "id": "22", "type": 2 }),
        ));
        session.observe(&Dispatch::new(
            "CHANNEL_CREATE",
            None,
            json!({ "id": "1003", "guild_id": "100" }),
        ));
        session.observe(&Dispatch::new(
            "GUILD_EMOJIS_UPDATE",
            None,
            json!({ "guild_id": "100", "emojis": [{ "id": "5001" }] }),
        ));
        session.observe(&Dispatch::new(
            "USER_UPDATE",
            None,
            json!({ "id": "10", "premium_type": 2 }),
        ));

        assert!(!session.blocked_users.contains(&Snowflake(20)));
        assert!(session.blocked_users.contains(&Snowflake(22)));
        assert_eq!(
            session.guild_of_channel(Snowflake(1003)),
            Some(Snowflake(100))
        );
        assert!(!session.emoji_guilds.contains_key(&Snowflake(5000)));
        assert!(session.emoji_guilds.contains_key(&Snowflake(5001)));
        assert_eq!(session.premium, PremiumType::Nitro);
    }

    #[test]
    fn guild_delete_forgets_owned_items_unless_outage() {
        let mut session = Session::default();

        session.observe(&ready());

        session.observe(&Dispatch::new(
            "GUILD_DELETE",
            None,
            json!({ "id": "100", "unavailable": true }),
        ));

        assert!(session.guild_of_channel(Snowflake(1000)).is_some());

        session.observe(&Dispatch::new("GUILD_DELETE", None, json!({ "id": "100" })));

        assert!(session.guild_of_channel(Snowflake(1000)).is_none());
        assert!(session.emoji_guilds.is_empty());
    }
}
