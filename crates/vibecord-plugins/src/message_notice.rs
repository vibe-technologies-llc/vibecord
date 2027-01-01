use std::collections::HashMap;

use serde_json::Value;
use vibecord_plugin_api::{Dispatch, Notice, Session, Snowflake};

use crate::{carriers, markdown};

const EPHEMERAL: u64 = 1 << 6;
const BODY_CHARS: usize = 200;

pub const NAME_EVENTS: &[&str] = &[
    "READY",
    "GUILD_CREATE",
    "GUILD_UPDATE",
    "CHANNEL_CREATE",
    "CHANNEL_UPDATE",
    "THREAD_CREATE",
    "THREAD_UPDATE",
];

fn items<'a>(value: &'a Value, key: &str) -> impl Iterator<Item = &'a Value> {
    value
        .get(key)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
}

fn name_of(value: &Value) -> Option<String> {
    value
        .get("name")
        .or_else(|| value.pointer("/properties/name"))
        .and_then(Value::as_str)
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
}

#[derive(Default)]
pub struct Names {
    guilds: HashMap<Snowflake, String>,
    channels: HashMap<Snowflake, String>,
}

impl Names {
    pub fn observe(&mut self, event: &Dispatch) {
        let data = &event.data;

        match event.name.as_str() {
            "READY" => {
                self.guilds.clear();
                self.channels.clear();

                for guild in items(data, "guilds") {
                    self.guild(guild);
                }
            }

            "GUILD_CREATE" | "GUILD_UPDATE" => self.guild(data),

            "CHANNEL_CREATE" | "CHANNEL_UPDATE" | "THREAD_CREATE" | "THREAD_UPDATE" => {
                self.channel(data);
            }

            _ => {}
        }
    }

    fn guild(&mut self, guild: &Value) {
        if let (Some(id), Some(name)) = (Snowflake::field(guild, "id"), name_of(guild)) {
            self.guilds.insert(id, name);
        }

        for channel in items(guild, "channels").chain(items(guild, "threads")) {
            self.channel(channel);
        }
    }

    fn channel(&mut self, channel: &Value) {
        if let (Some(id), Some(name)) = (Snowflake::field(channel, "id"), name_of(channel)) {
            self.channels.insert(id, name);
        }
    }

    pub fn guild_name(&self, guild: Snowflake) -> Option<&str> {
        self.guilds.get(&guild).map(String::as_str)
    }

    fn guild_label(&self, guild: Snowflake) -> String {
        self.guilds
            .get(&guild)
            .cloned()
            .unwrap_or_else(|| format!("server {guild}"))
    }

    fn channel_label(&self, channel: Snowflake) -> String {
        match self.channels.get(&channel) {
            Some(name) => format!("#{name}"),
            None => format!("<#{channel}>"),
        }
    }
}

pub struct Incoming<'a> {
    pub message: &'a Value,
    pub author: Snowflake,
    pub channel: Snowflake,
    pub guild: Option<Snowflake>,
}

pub fn incoming<'a>(session: &Session, message: &'a Value) -> Option<Incoming<'a>> {
    let author = carriers::author_of(message)?;
    let channel = Snowflake::field(message, "channel_id")?;
    let flags = message.get("flags").and_then(Value::as_u64).unwrap_or(0);

    if flags & EPHEMERAL != 0 || session.is_self(author) || session.blocked_users.contains(&author)
    {
        return None;
    }

    Some(Incoming {
        message,
        author,
        channel,
        guild: Snowflake::field(message, "guild_id").or_else(|| session.guild_of_channel(channel)),
    })
}

fn counted(count: usize, noun: &str) -> Option<String> {
    match count {
        0 => None,
        1 => Some(format!("[1 {noun}]")),
        _ => Some(format!("[{count} {noun}s]")),
    }
}

pub fn clipped(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        return text.to_owned();
    }

    let mut out: String = text.chars().take(limit.saturating_sub(1)).collect();

    out.push('…');
    out
}

impl Incoming<'_> {
    fn author_name(&self) -> String {
        let text = |pointer: &str| {
            self.message
                .pointer(pointer)
                .and_then(Value::as_str)
                .filter(|name| !name.is_empty())
        };

        text("/member/nick")
            .or_else(|| text("/author/global_name"))
            .or_else(|| text("/author/username"))
            .map_or_else(|| format!("user {}", self.author), str::to_owned)
    }

    pub fn content(&self) -> &str {
        self.message
            .get("content")
            .and_then(Value::as_str)
            .unwrap_or_default()
    }

    pub fn body(&self) -> String {
        let count = |key: &str| items(self.message, key).count();
        let mut parts = Vec::new();
        let content = markdown::readable_mentions(self.content(), self.message);

        if !content.trim().is_empty() {
            parts.push(content);
        }

        parts.extend(counted(count("attachments"), "attachment"));
        parts.extend(counted(count("sticker_items"), "sticker"));

        if parts.is_empty() {
            parts.extend(counted(count("embeds"), "embed"));
        }

        clipped(&parts.join(" "), BODY_CHARS)
    }

    pub fn title(&self, names: &Names) -> String {
        match self.guild {
            Some(guild) => format!(
                "{} ({}, {})",
                self.author_name(),
                names.guild_label(guild),
                names.channel_label(self.channel)
            ),
            None => self.author_name(),
        }
    }

    pub fn notice(&self, names: &Names) -> Notice {
        Notice::new(self.title(names), self.body())
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn session() -> Session {
        Session {
            user_id: Some(Snowflake(1)),
            blocked_users: [Snowflake(3)].into(),
            ..Session::default()
        }
    }

    fn message(author: u64) -> Value {
        json!({ "channel_id": "50", "author": { "id": author.to_string(), "username": "kim" } })
    }

    #[test]
    fn own_blocked_ephemeral_and_malformed_messages_are_skipped() {
        let session = session();
        let mut ephemeral = message(2);

        ephemeral["flags"] = json!(EPHEMERAL);

        assert!(incoming(&session, &message(2)).is_some());
        assert!(incoming(&session, &message(1)).is_none());
        assert!(incoming(&session, &message(3)).is_none());
        assert!(incoming(&session, &ephemeral).is_none());
        assert!(incoming(&session, &json!([1])).is_none());
        assert!(incoming(&session, &json!({ "channel_id": "50" })).is_none());
    }

    #[test]
    fn a_notice_names_the_place_and_reads_mentions() {
        let mut names = Names::default();
        let session = session();
        let mut data = message(2);

        names.observe(&Dispatch::new(
            "READY",
            None,
            json!({ "guilds": [{ "id": "9", "properties": { "name": "Home" },
                "channels": [{ "id": "50", "name": "general" }] }] }),
        ));
        data["guild_id"] = json!("9");
        data["content"] = json!("hi <@1>");
        data["mentions"] = json!([{ "id": "1", "username": "me" }]);
        data["attachments"] = json!([{}, {}]);

        let notice = incoming(&session, &data).unwrap().notice(&names);

        assert_eq!(notice.title, "kim (Home, #general)");
        assert_eq!(notice.body, "hi @me [2 attachments]");

        let unknown = incoming(&session, &data).unwrap().title(&Names::default());

        assert_eq!(unknown, "kim (server 9, <#50>)");
    }

    #[test]
    fn long_bodies_are_cut() {
        let session = session();
        let mut data = message(2);

        data["content"] = json!("é".repeat(500));

        let body = incoming(&session, &data).unwrap().body();

        assert_eq!(body.chars().count(), BODY_CHARS);
        assert!(body.ends_with('…'));
    }
}
