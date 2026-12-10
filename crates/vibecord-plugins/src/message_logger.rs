use std::collections::{HashMap, VecDeque};

use serde_json::{Value, json};
use vibecord_plugin_api::{
    Dispatch, DispatchFlow, HookContext, Plugin, PluginMeta, PluginSettings, SettingKind,
    SettingSpec, Snowflake,
};

static META: PluginMeta = PluginMeta {
    id: "message-logger",
    name: "MessageLogger",
    description: "Keeps deleted messages visible and shows the previous text of edited ones.",
    authors: &["vibecord"],
    enabled_by_default: true,
    settings: &[
        SettingSpec {
            key: "log_deletes",
            description: "Keep deleted messages in place, marked as deleted.",
            kind: SettingKind::Bool { default: true },
        },
        SettingSpec {
            key: "log_edits",
            description: "Show the earlier versions of edited messages.",
            kind: SettingKind::Bool { default: true },
        },
        SettingSpec {
            key: "ignore_bots",
            description: "Do not log messages sent by bots.",
            kind: SettingKind::Bool { default: false },
        },
        SettingSpec {
            key: "ignore_self",
            description: "Do not log your own messages.",
            kind: SettingKind::Bool { default: true },
        },
        SettingSpec {
            key: "cache_size",
            description: "How many recent messages to remember.",
            kind: SettingKind::Integer {
                default: 5000,
                min: 100,
                max: 200_000,
            },
        },
        SettingSpec {
            key: "deleted_marker",
            description: "Line appended to deleted messages.",
            kind: SettingKind::Text {
                default: "-# [deleted]",
            },
        },
        SettingSpec {
            key: "edited_prefix",
            description: "Prefix of each line that shows an earlier version.",
            kind: SettingKind::Text {
                default: "-# [edited] ",
            },
        },
    ],
};

struct Remembered {
    message: Value,
    history: Vec<String>,
}

pub struct MessageLogger {
    log_deletes: bool,
    log_edits: bool,
    ignore_bots: bool,
    ignore_self: bool,
    capacity: usize,
    deleted_marker: String,
    edited_prefix: String,
    messages: HashMap<Snowflake, Remembered>,
    arrival: VecDeque<Snowflake>,
}

impl Default for MessageLogger {
    fn default() -> Self {
        Self {
            log_deletes: true,
            log_edits: true,
            ignore_bots: false,
            ignore_self: true,
            capacity: 5000,
            deleted_marker: "-# [deleted]".into(),
            edited_prefix: "-# [edited] ".into(),
            messages: HashMap::new(),
            arrival: VecDeque::new(),
        }
    }
}

impl MessageLogger {
    fn is_ignored(&self, context: HookContext<'_>, message: &Value) -> bool {
        let author = message.get("author");
        let is_bot = author
            .and_then(|author| author.get("bot"))
            .and_then(Value::as_bool)
            == Some(true);
        let is_self = author
            .and_then(|author| Snowflake::field(author, "id"))
            .is_some_and(|id| context.session.is_self(id));

        (self.ignore_bots && is_bot) || (self.ignore_self && is_self)
    }

    fn remember(&mut self, id: Snowflake, message: Value) {
        let previous = self.messages.insert(
            id,
            Remembered {
                message,
                history: Vec::new(),
            },
        );

        if previous.is_none() {
            self.arrival.push_back(id);
        }

        while self.arrival.len() > self.capacity {
            if let Some(oldest) = self.arrival.pop_front() {
                self.messages.remove(&oldest);
            }
        }
    }

    fn content(message: &Value) -> &str {
        message
            .get("content")
            .and_then(Value::as_str)
            .unwrap_or_default()
    }

    fn decorate(&self, content: &str, history: &[String], deleted: bool) -> String {
        let mut lines: Vec<String> = Vec::with_capacity(history.len() + 2);

        if !content.is_empty() {
            lines.push(content.to_owned());
        }

        if self.log_edits {
            lines.extend(
                history
                    .iter()
                    .map(|old| format!("{}{}", self.edited_prefix, old.replace('\n', " "))),
            );
        }

        if deleted {
            lines.push(self.deleted_marker.clone());
        }

        lines.join("\n")
    }

    fn on_create(&mut self, context: HookContext<'_>, event: &Dispatch) -> DispatchFlow {
        if let Some(id) = Snowflake::field(&event.data, "id")
            && !self.is_ignored(context, &event.data)
        {
            self.remember(id, event.data.clone());
        }

        DispatchFlow::Forward
    }

    fn on_update(&mut self, event: &mut Dispatch) -> DispatchFlow {
        let Some(id) = Snowflake::field(&event.data, "id") else {
            return DispatchFlow::Forward;
        };

        let Some(new_content) = event
            .data
            .get("content")
            .and_then(Value::as_str)
            .map(str::to_owned)
        else {
            return DispatchFlow::Forward;
        };

        let log_edits = self.log_edits;

        let Some(remembered) = self.messages.get_mut(&id) else {
            return DispatchFlow::Forward;
        };

        let old_content = Self::content(&remembered.message).to_owned();

        if log_edits && old_content != new_content && !old_content.is_empty() {
            remembered.history.push(old_content);
        }

        remembered.message = event.data.clone();

        let history = remembered.history.clone();

        if log_edits && !history.is_empty() {
            event.data["content"] = Value::String(self.decorate(&new_content, &history, false));
        }

        DispatchFlow::Forward
    }

    fn tombstone(&mut self, id: Snowflake, seq: Option<u64>, location: &Value) -> Option<Dispatch> {
        let Remembered {
            mut message,
            history,
        } = self.messages.remove(&id)?;

        let content = self.decorate(Self::content(&message), &history, true);

        message["content"] = Value::String(content);

        for key in ["channel_id", "guild_id"] {
            if let Some(value) = location.get(key) {
                message[key] = value.clone();
            }
        }

        Some(Dispatch::new("MESSAGE_UPDATE", seq, message))
    }

    fn on_delete(&mut self, event: &Dispatch) -> DispatchFlow {
        let tombstone = Snowflake::field(&event.data, "id")
            .and_then(|id| self.tombstone(id, event.seq, &event.data));

        match tombstone {
            Some(update) => DispatchFlow::Replace(vec![update]),
            None => DispatchFlow::Forward,
        }
    }

    fn on_delete_bulk(&mut self, event: &Dispatch) -> DispatchFlow {
        let ids: Vec<Snowflake> = event
            .data
            .get("ids")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Snowflake::from_json)
            .collect();

        let mut replacements = Vec::new();
        let mut forgotten = Vec::new();

        for id in ids {
            match self.tombstone(id, event.seq, &event.data) {
                Some(update) => replacements.push(update),
                None => forgotten.push(Value::String(id.to_string())),
            }
        }

        if replacements.is_empty() {
            return DispatchFlow::Forward;
        }

        if !forgotten.is_empty() {
            let mut remainder = event.data.clone();

            remainder["ids"] = json!(forgotten);
            replacements.push(Dispatch::new("MESSAGE_DELETE_BULK", event.seq, remainder));
        }

        DispatchFlow::Replace(replacements)
    }
}

impl Plugin for MessageLogger {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn configure(&mut self, settings: &PluginSettings) {
        self.log_deletes = settings.bool("log_deletes");
        self.log_edits = settings.bool("log_edits");
        self.ignore_bots = settings.bool("ignore_bots");
        self.ignore_self = settings.bool("ignore_self");
        self.capacity = usize::try_from(settings.integer("cache_size")).unwrap_or(usize::MAX);
        self.deleted_marker = settings.text("deleted_marker").to_owned();
        self.edited_prefix = settings.text("edited_prefix").to_owned();
    }

    fn wants_dispatch(&self, name: &str) -> bool {
        match name {
            "MESSAGE_CREATE" | "MESSAGE_UPDATE" => self.log_deletes || self.log_edits,
            "MESSAGE_DELETE" | "MESSAGE_DELETE_BULK" => self.log_deletes,
            _ => false,
        }
    }

    fn on_dispatch(&mut self, context: HookContext<'_>, event: &mut Dispatch) -> DispatchFlow {
        match event.name.as_str() {
            "MESSAGE_CREATE" => self.on_create(context, event),
            "MESSAGE_UPDATE" => self.on_update(event),
            "MESSAGE_DELETE" => self.on_delete(event),
            "MESSAGE_DELETE_BULK" => self.on_delete_bulk(event),
            _ => DispatchFlow::Forward,
        }
    }
}

#[cfg(test)]
mod tests {
    use vibecord_plugin_api::Session;

    use super::*;
    use crate::testing::{configured, context};

    fn created(id: &str, author: &str, content: &str) -> Dispatch {
        Dispatch::new(
            "MESSAGE_CREATE",
            Some(1),
            json!({ "id": id, "channel_id": "50", "author": { "id": author }, "content": content }),
        )
    }

    fn logger() -> MessageLogger {
        configured(MessageLogger::default(), json!({}))
    }

    #[test]
    fn deleted_message_becomes_marked_update() {
        let session = Session::default();
        let mut plugin = logger();

        plugin.on_dispatch(context(&session), &mut created("1", "9", "hello"));

        let mut delete = Dispatch::new(
            "MESSAGE_DELETE",
            Some(2),
            json!({ "id": "1", "channel_id": "50" }),
        );

        let flow = plugin.on_dispatch(context(&session), &mut delete);

        let DispatchFlow::Replace(events) = flow else {
            panic!("expected a replacement, got {flow:?}");
        };

        assert_eq!(events.len(), 1);
        assert_eq!(events[0].name, "MESSAGE_UPDATE");
        assert_eq!(events[0].seq, Some(2));
        assert_eq!(events[0].data["content"], json!("hello\n-# [deleted]"));
        assert_eq!(events[0].data["channel_id"], json!("50"));
    }

    #[test]
    fn unknown_deletions_pass_through() {
        let session = Session::default();
        let mut plugin = logger();
        let mut delete = Dispatch::new(
            "MESSAGE_DELETE",
            Some(2),
            json!({ "id": "1", "channel_id": "50" }),
        );

        assert_eq!(
            plugin.on_dispatch(context(&session), &mut delete),
            DispatchFlow::Forward
        );
    }

    #[test]
    fn edits_show_history_and_survive_deletion() {
        let session = Session::default();
        let mut plugin = logger();

        plugin.on_dispatch(context(&session), &mut created("1", "9", "first"));

        let mut edit = Dispatch::new(
            "MESSAGE_UPDATE",
            Some(2),
            json!({ "id": "1", "channel_id": "50", "content": "second" }),
        );

        plugin.on_dispatch(context(&session), &mut edit);

        assert_eq!(edit.data["content"], json!("second\n-# [edited] first"));

        let mut delete = Dispatch::new(
            "MESSAGE_DELETE",
            Some(3),
            json!({ "id": "1", "channel_id": "50" }),
        );

        let DispatchFlow::Replace(events) = plugin.on_dispatch(context(&session), &mut delete)
        else {
            panic!("expected a replacement");
        };

        assert_eq!(
            events[0].data["content"],
            json!("second\n-# [edited] first\n-# [deleted]")
        );
    }

    #[test]
    fn bulk_delete_splits_known_and_unknown_ids() {
        let session = Session::default();
        let mut plugin = logger();

        plugin.on_dispatch(context(&session), &mut created("1", "9", "kept"));

        let mut bulk = Dispatch::new(
            "MESSAGE_DELETE_BULK",
            Some(4),
            json!({ "ids": ["1", "2"], "channel_id": "50" }),
        );

        let DispatchFlow::Replace(events) = plugin.on_dispatch(context(&session), &mut bulk) else {
            panic!("expected a replacement");
        };

        assert_eq!(events.len(), 2);
        assert_eq!(events[0].name, "MESSAGE_UPDATE");
        assert_eq!(events[1].name, "MESSAGE_DELETE_BULK");
        assert_eq!(events[1].data["ids"], json!(["2"]));
    }

    #[test]
    fn own_messages_are_ignored_by_default() {
        let session = Session {
            user_id: Some(Snowflake(9)),
            ..Session::default()
        };
        let mut plugin = logger();

        plugin.on_dispatch(context(&session), &mut created("1", "9", "mine"));

        let mut delete = Dispatch::new("MESSAGE_DELETE", Some(2), json!({ "id": "1" }));

        assert_eq!(
            plugin.on_dispatch(context(&session), &mut delete),
            DispatchFlow::Forward
        );
    }

    #[test]
    fn cache_evicts_oldest_messages() {
        let session = Session::default();
        let mut plugin = configured(MessageLogger::default(), json!({ "cache_size": 100 }));

        for id in 1..=101 {
            plugin.on_dispatch(context(&session), &mut created(&id.to_string(), "9", "x"));
        }

        assert!(!plugin.messages.contains_key(&Snowflake(1)));
        assert!(plugin.messages.contains_key(&Snowflake(101)));
        assert_eq!(plugin.arrival.len(), 100);
    }
}
