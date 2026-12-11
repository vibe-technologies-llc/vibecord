use std::collections::{HashMap, VecDeque};

use serde_json::{Value, json};
use vibecord_plugin_api::{
    ChatCommand, ChatInvocation, CommandReply, Dispatch, DispatchFlow, Effect, HookContext,
    MessageCommand, MessageInvocation, Plugin, PluginMeta, PluginSettings, SettingKind,
    SettingSpec, Snowflake, Timestamp, TimestampStyle,
};

use crate::markdown;

const EDIT_HISTORY: &str = "Edit History";
const REMOVE_DELETED: &str = "Remove Deleted";
const FAINT_STYLE: &str = "faint";
const RED_STYLE: &str = "red";
const SUBTEXT_STYLE: &str = "subtext";
const SUBTEXT_MARK: &str = "-# ";
const ANSI_RED: &str = "\u{1b}[31m";
const ANSI_RESET: &str = "\u{1b}[0m";
const SEPARATOR: &str = " · ";
const NO_TEXT: &str = "(no text)";
const DELETED_NOTE: &str = "(deleted)";
const MESSAGE_LOG: &str = "message-log";
const LOG_VERSION: u64 = 1;

static META: PluginMeta = PluginMeta {
    id: "message-logger",
    name: "Message Logger",
    description: "Keeps deleted messages in view, faint and marked (deleted), and shows the earlier text of edited ones above them, faint.",
    authors: &["vibecord"],
    enabled_by_default: true,
    message_commands: &[
        MessageCommand {
            name: EDIT_HISTORY,
            description: "Lists every version of the message Message Logger saw.",
        },
        MessageCommand {
            name: REMOVE_DELETED,
            description: "Removes a deleted message that Message Logger kept in view.",
        },
    ],
    chat_commands: &[ChatCommand {
        name: MESSAGE_LOG,
        description: "List the deleted and edited messages Message Logger saved for this channel",
        options: &[],
    }],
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
            key: "log_size",
            description: "How many deleted or edited messages to keep across launches for /message-log (0 keeps none).",
            kind: SettingKind::Integer {
                default: 500,
                min: 0,
                max: 10_000,
            },
        },
        SettingSpec {
            key: "deleted_style",
            description: "How a deleted message is drawn: a faint line marked (deleted) like an earlier version of an edited one, red text in a code block, or unchanged with a note under it.",
            kind: SettingKind::Choice {
                default: FAINT_STYLE,
                options: &[FAINT_STYLE, RED_STYLE, SUBTEXT_STYLE],
            },
        },
        SettingSpec {
            key: "deleted_marker",
            description: "Note under a deleted message, followed by when it was deleted (empty for none).",
            kind: SettingKind::Text { default: "" },
        },
        SettingSpec {
            key: "edited_prefix",
            description: "Mark in front of each earlier version of an edited message.",
            kind: SettingKind::Text { default: "" },
        },
        SettingSpec {
            key: "edited_suffix",
            description: "Mark after each earlier version of an edited message.",
            kind: SettingKind::Text {
                default: "(edited)",
            },
        },
    ],
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DeletedStyle {
    Faint,
    Red,
    Subtext,
}

#[derive(Clone, Debug, PartialEq)]
struct Version {
    content: String,
    replaced_at: Timestamp,
}

#[derive(Clone, Debug, PartialEq)]
struct Logged {
    id: Snowflake,
    channel: Snowflake,
    author: String,
    content: String,
    attachments: Vec<String>,
    versions: Vec<Version>,
    deleted_at: Option<Timestamp>,
}

impl Logged {
    fn to_json(&self) -> Value {
        json!({
            "id": self.id.json(),
            "channel_id": self.channel.json(),
            "author": self.author,
            "content": self.content,
            "attachments": self.attachments,
            "versions": self.versions.iter().map(|version| json!({
                "content": version.content,
                "replaced_at": version.replaced_at.unix_millis,
            })).collect::<Vec<_>>(),
            "deleted_at": self.deleted_at.map(|moment| moment.unix_millis),
        })
    }

    fn from_json(value: &Value) -> Option<Self> {
        let text = |key: &str| value.get(key).and_then(Value::as_str).map(str::to_owned);

        Some(Self {
            id: Snowflake::field(value, "id")?,
            channel: Snowflake::field(value, "channel_id")?,
            author: text("author").unwrap_or_default(),
            content: text("content").unwrap_or_default(),
            attachments: value
                .get("attachments")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect(),
            versions: value
                .get("versions")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|version| {
                    Some(Version {
                        content: version.get("content")?.as_str()?.to_owned(),
                        replaced_at: Timestamp::from_unix_millis(
                            version.get("replaced_at")?.as_i64()?,
                        ),
                    })
                })
                .collect(),
            deleted_at: value
                .get("deleted_at")
                .and_then(Value::as_i64)
                .map(Timestamp::from_unix_millis),
        })
    }
}

struct Remembered {
    message: Value,
    history: Vec<Version>,
    deleted_at: Option<Timestamp>,
}

pub struct MessageLogger {
    log_deletes: bool,
    log_edits: bool,
    ignore_bots: bool,
    ignore_self: bool,
    capacity: usize,
    deleted_style: DeletedStyle,
    deleted_marker: String,
    edited_prefix: String,
    edited_suffix: String,
    messages: HashMap<Snowflake, Remembered>,
    arrival: VecDeque<Snowflake>,
    log_size: usize,
    log: VecDeque<Logged>,
    pending: Vec<Effect>,
}

impl Default for MessageLogger {
    fn default() -> Self {
        let mut logger = Self {
            log_deletes: true,
            log_edits: true,
            ignore_bots: false,
            ignore_self: true,
            capacity: 0,
            deleted_style: DeletedStyle::Faint,
            deleted_marker: String::new(),
            edited_prefix: String::new(),
            edited_suffix: String::new(),
            messages: HashMap::new(),
            arrival: VecDeque::new(),
            log_size: 0,
            log: VecDeque::new(),
            pending: Vec::new(),
        };

        logger.configure(&PluginSettings::defaults(META.settings));
        logger
    }
}

fn author_name(message: &Value) -> String {
    let author = message.get("author");

    ["global_name", "username"]
        .iter()
        .find_map(|key| {
            author
                .and_then(|author| author.get(*key))
                .and_then(Value::as_str)
        })
        .unwrap_or("someone")
        .to_owned()
}

impl MessageLogger {
    fn save_log(&mut self) {
        self.pending.push(Effect::Save(json!({
            "version": LOG_VERSION,
            "log": self.log.iter().map(Logged::to_json).collect::<Vec<_>>(),
        })));
    }

    fn trim_log(&mut self) -> bool {
        let before = self.log.len();

        while self.log.len() > self.log_size {
            self.log.pop_front();
        }

        self.log.len() != before
    }

    fn record(&mut self, id: Snowflake) {
        if self.log_size == 0 {
            return;
        }

        let Some(remembered) = self.messages.get(&id) else {
            return;
        };
        let Some(channel) = Snowflake::field(&remembered.message, "channel_id") else {
            return;
        };

        let entry = Logged {
            id,
            channel,
            author: author_name(&remembered.message),
            content: Self::content(&remembered.message).to_owned(),
            attachments: remembered
                .message
                .get("attachments")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|attachment| attachment.get("filename").and_then(Value::as_str))
                .map(str::to_owned)
                .collect(),
            versions: remembered.history.clone(),
            deleted_at: remembered.deleted_at,
        };

        self.log.retain(|logged| logged.id != id);
        self.log.push_back(entry);
        self.trim_log();
        self.save_log();
    }

    fn channel_log(&self, channel: Snowflake) -> String {
        let entries: Vec<String> = self
            .log
            .iter()
            .filter(|logged| logged.channel == channel)
            .map(|logged| {
                let quote = |text: &str| {
                    if text.trim().is_empty() {
                        format!("> *{NO_TEXT}*")
                    } else {
                        text.lines()
                            .map(|line| format!("> {line}"))
                            .collect::<Vec<_>>()
                            .join("\n")
                    }
                };
                let mut lines = vec![match logged.deleted_at {
                    Some(at) => format!(
                        "**{}** · deleted {}",
                        logged.author,
                        at.markdown(TimestampStyle::Relative)
                    ),
                    None => format!(
                        "**{}** · edited, sent {}",
                        logged.author,
                        logged.id.created_at().markdown(TimestampStyle::Relative)
                    ),
                }];

                for version in &logged.versions {
                    lines.push(quote(&version.content));
                    lines.push(markdown::subtext(&format!(
                        "replaced {}",
                        version.replaced_at.markdown(TimestampStyle::Relative)
                    )));
                }

                lines.push(quote(&logged.content));

                if !logged.attachments.is_empty() {
                    lines.push(markdown::subtext(&format!(
                        "Attachments: {}",
                        logged.attachments.join(", ")
                    )));
                }

                lines.join("\n")
            })
            .collect();

        if entries.is_empty() {
            return "Message Logger has saved no deleted or edited messages for this channel."
                .to_owned();
        }

        entries.join("\n\n")
    }

    fn is_ignored(&self, context: HookContext<'_>, message: &Value) -> bool {
        let author = message.get("author");
        let is_bot = author
            .and_then(|author| author.get("bot"))
            .and_then(Value::as_bool)
            == Some(true);
        (self.ignore_bots && is_bot) || (self.ignore_self && Self::is_own(context, message))
    }

    fn remember(&mut self, id: Snowflake, message: Value) {
        let previous = self.messages.insert(
            id,
            Remembered {
                message,
                history: Vec::new(),
                deleted_at: None,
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

    fn earlier_versions(&self, history: &[Version]) -> Vec<String> {
        if !self.log_edits {
            return Vec::new();
        }

        history
            .iter()
            .map(|version| {
                let text = if version.content.trim().is_empty() {
                    NO_TEXT
                } else {
                    version.content.as_str()
                };
                let marked: Vec<&str> = [self.edited_prefix.as_str(), text, &self.edited_suffix]
                    .into_iter()
                    .filter(|part| !part.is_empty())
                    .collect();

                markdown::subtext(&marked.join(" "))
            })
            .collect()
    }

    fn edited(&self, content: &str, history: &[Version]) -> String {
        let mut lines = self.earlier_versions(history);

        lines.push(content.to_owned());
        lines.retain(|line| !line.is_empty());
        lines.join("\n")
    }

    fn deleted(&self, message: &Value, history: &[Version], deleted_at: Timestamp) -> String {
        let content = Self::content(message);
        let mut lines = self.earlier_versions(history);

        match self.deleted_style {
            DeletedStyle::Faint => lines.extend(self.faint_deleted(content)),
            DeletedStyle::Red => {
                let readable = if content.trim().is_empty() {
                    DELETED_NOTE.to_owned()
                } else {
                    markdown::readable_mentions(content, message)
                };
                let red: Vec<String> = markdown::escape_fences(&readable)
                    .lines()
                    .map(|line| format!("{ANSI_RED}{line}{ANSI_RESET}"))
                    .collect();

                lines.push(format!("```ansi\n{}\n```", red.join("\n")));
            }
            DeletedStyle::Subtext if !content.is_empty() => lines.push(content.to_owned()),
            DeletedStyle::Subtext => {}
        }

        if !self.deleted_marker.is_empty() {
            lines.push(markdown::subtext(&format!(
                "{}{SEPARATOR}{}",
                self.deleted_marker,
                deleted_at.markdown(TimestampStyle::Relative)
            )));
        } else if self.deleted_style == DeletedStyle::Subtext {
            lines.push(markdown::subtext(DELETED_NOTE));
        }

        lines.join("\n")
    }

    fn faint_deleted(&self, content: &str) -> Option<String> {
        let note = if self.deleted_marker.is_empty() {
            DELETED_NOTE
        } else {
            ""
        };

        let marked: Vec<&str> = [content.trim_end(), note]
            .into_iter()
            .filter(|part| !part.is_empty())
            .collect();

        Some(markdown::subtext(&marked.join(" "))).filter(|text| !text.is_empty())
    }

    fn is_own(context: HookContext<'_>, message: &Value) -> bool {
        message
            .get("author")
            .and_then(|author| Snowflake::field(author, "id"))
            .is_some_and(|id| context.session.is_self(id))
    }

    fn on_create(&mut self, context: HookContext<'_>, event: &Dispatch) -> DispatchFlow {
        if let Some(id) = Snowflake::field(&event.data, "id")
            && !self.is_ignored(context, &event.data)
        {
            self.remember(id, event.data.clone());
        }

        DispatchFlow::Forward
    }

    fn on_update(&mut self, context: HookContext<'_>, event: &mut Dispatch) -> DispatchFlow {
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

        if remembered.deleted_at.is_some() {
            return DispatchFlow::Drop;
        }

        let old_content = Self::content(&remembered.message).to_owned();
        let changed = old_content != new_content;

        if log_edits && changed {
            remembered.history.push(Version {
                content: old_content,
                replaced_at: context.now,
            });
        }

        match (remembered.message.as_object_mut(), event.data.as_object()) {
            (Some(kept), Some(update)) => {
                for (key, value) in update {
                    kept.insert(key.clone(), value.clone());
                }
            }
            _ => remembered.message = event.data.clone(),
        }

        if log_edits && changed {
            self.record(id);
        }

        let Some(remembered) = self.messages.get(&id) else {
            return DispatchFlow::Forward;
        };

        if log_edits
            && !remembered.history.is_empty()
            && !Self::is_own(context, &remembered.message)
        {
            event.data["content"] = Value::String(self.edited(&new_content, &remembered.history));
        }

        DispatchFlow::Forward
    }

    fn tombstone(
        &mut self,
        id: Snowflake,
        seq: Option<u64>,
        location: &Value,
        now: Timestamp,
    ) -> Option<Dispatch> {
        let remembered = self.messages.get(&id)?;

        if remembered.deleted_at.is_some() {
            return None;
        }

        let mut message = remembered.message.clone();

        message["content"] =
            Value::String(self.deleted(&remembered.message, &remembered.history, now));

        for key in ["channel_id", "guild_id"] {
            if let Some(value) = location.get(key) {
                message[key] = value.clone();
            }
        }

        if let Some(remembered) = self.messages.get_mut(&id) {
            remembered.deleted_at = Some(now);
        }

        self.record(id);

        Some(Dispatch::new("MESSAGE_UPDATE", seq, message))
    }

    fn on_delete(&mut self, context: HookContext<'_>, event: &Dispatch) -> DispatchFlow {
        let tombstone = Snowflake::field(&event.data, "id")
            .and_then(|id| self.tombstone(id, event.seq, &event.data, context.now));

        match tombstone {
            Some(update) => DispatchFlow::Replace(vec![update]),
            None => DispatchFlow::Forward,
        }
    }

    fn on_delete_bulk(&mut self, context: HookContext<'_>, event: &Dispatch) -> DispatchFlow {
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
            match self.tombstone(id, event.seq, &event.data, context.now) {
                Some(update) => replacements.push(update),
                None => forgotten.push(id.json()),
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

    fn history_report(&self, id: Snowflake) -> String {
        let Some(remembered) = self.messages.get(&id) else {
            return "Message Logger has not seen this message change since Discord started."
                .to_owned();
        };

        let mut written_at = id.created_at();
        let mut sections = vec!["**Edit history**".to_owned()];

        for version in &remembered.history {
            sections.push(Self::version_section(&version.content, written_at));
            written_at = version.replaced_at;
        }

        sections.push(Self::version_section(
            Self::content(&remembered.message),
            written_at,
        ));

        if let Some(deleted_at) = remembered.deleted_at {
            sections.push(format!(
                "Deleted {}",
                deleted_at.markdown(TimestampStyle::ShortDateTime)
            ));
        }

        if remembered.history.is_empty() && remembered.deleted_at.is_none() {
            sections.push("-# Not edited while Message Logger watched.".to_owned());
        }

        sections.join("\n")
    }

    fn version_section(content: &str, written_at: Timestamp) -> String {
        let quoted = if content.trim().is_empty() {
            format!("> *{NO_TEXT}*")
        } else {
            content
                .lines()
                .map(|line| format!("> {line}"))
                .collect::<Vec<_>>()
                .join("\n")
        };

        format!(
            "{}\n{quoted}",
            written_at.markdown(TimestampStyle::ShortDateTime)
        )
    }

    fn remove_deleted(&mut self, invocation: &MessageInvocation<'_>) -> CommandReply {
        let id = invocation.message_id;

        let is_deleted = self
            .messages
            .get(&id)
            .is_some_and(|remembered| remembered.deleted_at.is_some());

        if !is_deleted {
            return CommandReply::text(
                "This message was not deleted, so there is nothing to remove.",
            );
        }

        self.messages.remove(&id);
        self.arrival.retain(|kept| *kept != id);

        let mut deletion = json!({
            "id": id.json(),
            "channel_id": invocation.channel_id.json(),
        });

        if let Some(guild) = invocation.guild_id {
            deletion["guild_id"] = guild.json();
        }

        CommandReply::text("Removed the deleted message from view.").with_dispatch(Dispatch::new(
            "MESSAGE_DELETE",
            None,
            deletion,
        ))
    }
}

fn without_subtext_mark(text: &str) -> String {
    text.trim()
        .strip_prefix(SUBTEXT_MARK.trim_end())
        .unwrap_or(text.trim())
        .trim()
        .to_owned()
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
        self.deleted_style = match settings.text("deleted_style") {
            SUBTEXT_STYLE => DeletedStyle::Subtext,
            RED_STYLE => DeletedStyle::Red,
            _ => DeletedStyle::Faint,
        };
        self.deleted_marker = without_subtext_mark(settings.text("deleted_marker"));
        self.edited_prefix = without_subtext_mark(settings.text("edited_prefix"));
        self.edited_suffix = without_subtext_mark(settings.text("edited_suffix"));
        self.log_size = usize::try_from(settings.integer("log_size")).unwrap_or(usize::MAX);

        if self.trim_log() {
            self.save_log();
        }
    }

    fn restore(&mut self, saved: &Value) {
        if saved.get("version").and_then(Value::as_u64) != Some(LOG_VERSION) {
            return;
        }

        self.log = saved
            .get("log")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Logged::from_json)
            .collect();
        self.trim_log();
    }

    fn take_effects(&mut self) -> Vec<Effect> {
        std::mem::take(&mut self.pending)
    }

    fn on_chat_command(
        &mut self,
        _context: HookContext<'_>,
        invocation: &ChatInvocation<'_>,
    ) -> CommandReply {
        CommandReply::text(self.channel_log(invocation.channel_id))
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
            "MESSAGE_UPDATE" => self.on_update(context, event),
            "MESSAGE_DELETE" => self.on_delete(context, event),
            "MESSAGE_DELETE_BULK" => self.on_delete_bulk(context, event),
            _ => DispatchFlow::Forward,
        }
    }

    fn on_message_command(
        &mut self,
        _context: HookContext<'_>,
        invocation: &MessageInvocation<'_>,
    ) -> CommandReply {
        match invocation.command {
            EDIT_HISTORY => CommandReply::text(self.history_report(invocation.message_id)),
            REMOVE_DELETED => self.remove_deleted(invocation),
            _ => CommandReply::default(),
        }
    }
}

#[cfg(test)]
mod tests {
    use vibecord_plugin_api::Session;

    use super::*;
    use crate::testing::{NOW, configured, context};

    const STAMP: &str = "<t:1765400000:R>";

    fn created(id: &str, author: &str, content: &str) -> Dispatch {
        Dispatch::new(
            "MESSAGE_CREATE",
            Some(1),
            json!({ "id": id, "channel_id": "50", "author": { "id": author }, "content": content }),
        )
    }

    fn edit(id: &str, content: &str) -> Dispatch {
        Dispatch::new(
            "MESSAGE_UPDATE",
            Some(2),
            json!({ "id": id, "channel_id": "50", "content": content }),
        )
    }

    fn delete(id: &str) -> Dispatch {
        Dispatch::new(
            "MESSAGE_DELETE",
            Some(3),
            json!({ "id": id, "channel_id": "50" }),
        )
    }

    fn logger() -> MessageLogger {
        configured(MessageLogger::default(), json!({}))
    }

    fn red_logger() -> MessageLogger {
        configured(MessageLogger::default(), json!({ "deleted_style": "red" }))
    }

    fn replaced(flow: DispatchFlow) -> Vec<Dispatch> {
        match flow {
            DispatchFlow::Replace(events) => events,
            other => panic!("expected a replacement, got {other:?}"),
        }
    }

    fn invoke(plugin: &mut MessageLogger, command: &str, id: u64) -> CommandReply {
        let session = Session::default();

        plugin.on_message_command(
            context(&session),
            &MessageInvocation {
                command,
                message_id: Snowflake(id),
                channel_id: Snowflake(50),
                guild_id: Some(Snowflake(60)),
                message: None,
            },
        )
    }

    #[test]
    fn deleted_message_turns_fully_red() {
        let session = Session::default();
        let mut plugin = red_logger();

        plugin.on_dispatch(context(&session), &mut created("1", "9", "hello\nworld"));

        let events = replaced(plugin.on_dispatch(context(&session), &mut delete("1")));

        assert_eq!(events.len(), 1);
        assert_eq!(events[0].name, "MESSAGE_UPDATE");
        assert_eq!(events[0].seq, Some(3));
        assert_eq!(
            events[0].data["content"],
            json!("```ansi\n\u{1b}[31mhello\u{1b}[0m\n\u{1b}[31mworld\u{1b}[0m\n```")
        );
        assert_eq!(events[0].data["channel_id"], json!("50"));
    }

    #[test]
    fn a_deleted_message_is_drawn_faint_like_an_earlier_version() {
        let session = Session::default();
        let mut plugin = logger();
        let mut marked = configured(
            MessageLogger::default(),
            json!({ "deleted_marker": "gone" }),
        );

        plugin.on_dispatch(context(&session), &mut created("1", "9", "**hey**"));
        marked.on_dispatch(context(&session), &mut created("1", "9", "**hey**"));

        let events = replaced(plugin.on_dispatch(context(&session), &mut delete("1")));
        let marked_events = replaced(marked.on_dispatch(context(&session), &mut delete("1")));

        assert_eq!(events[0].data["content"], json!("-# **hey** (deleted)"));
        assert_eq!(
            marked_events[0].data["content"],
            json!(format!("-# **hey**\n-# gone · {STAMP}"))
        );
    }

    #[test]
    fn subtext_style_keeps_the_original_markdown() {
        let session = Session::default();
        let mut plugin = configured(
            MessageLogger::default(),
            json!({ "deleted_style": "subtext", "deleted_marker": "-# [deleted]" }),
        );

        plugin.on_dispatch(context(&session), &mut created("1", "9", "**hey**"));

        let events = replaced(plugin.on_dispatch(context(&session), &mut delete("1")));

        assert_eq!(
            events[0].data["content"],
            json!(format!("**hey**\n-# [deleted] · {STAMP}"))
        );
    }

    #[test]
    fn red_text_shows_names_instead_of_raw_mentions() {
        let session = Session::default();
        let mut plugin = red_logger();
        let mut message = created("1", "9", "hi <@5> ```x``` <:wave:7>");

        message.data["mentions"] = json!([{ "id": "5", "username": "kim" }]);
        plugin.on_dispatch(context(&session), &mut message);

        let events = replaced(plugin.on_dispatch(context(&session), &mut delete("1")));

        assert!(events[0].data["content"].as_str().unwrap().starts_with(
            "```ansi\n\u{1b}[31mhi @kim `\u{200b}``x`\u{200b}`` :wave:\u{1b}[0m\n```"
        ));
    }

    #[test]
    fn unknown_deletions_pass_through() {
        let session = Session::default();
        let mut plugin = logger();

        assert_eq!(
            plugin.on_dispatch(context(&session), &mut delete("1")),
            DispatchFlow::Forward
        );
    }

    #[test]
    fn edits_show_history_and_survive_deletion() {
        let session = Session::default();
        let mut plugin = logger();

        plugin.on_dispatch(context(&session), &mut created("1", "9", "first"));

        let mut second = edit("1", "second");

        plugin.on_dispatch(context(&session), &mut second);

        assert_eq!(second.data["content"], json!("-# first (edited)\nsecond"));

        let mut third = edit("1", "third\nline");

        plugin.on_dispatch(context(&session), &mut third);

        assert_eq!(
            third.data["content"],
            json!("-# first (edited)\n-# second (edited)\nthird\nline")
        );

        let events = replaced(plugin.on_dispatch(context(&session), &mut delete("1")));

        assert_eq!(
            events[0].data["content"],
            json!("-# first (edited)\n-# second (edited)\n-# third\n-# line (deleted)")
        );
    }

    #[test]
    fn multi_line_earlier_versions_stay_subtext() {
        let session = Session::default();
        let mut plugin = logger();

        plugin.on_dispatch(context(&session), &mut created("1", "9", "a\nb"));

        let mut update = edit("1", "c");

        plugin.on_dispatch(context(&session), &mut update);

        assert_eq!(update.data["content"], json!("-# a\n-# b (edited)\nc"));
    }

    #[test]
    fn unchanged_updates_keep_the_history_visible() {
        let session = Session::default();
        let mut plugin = logger();

        plugin.on_dispatch(context(&session), &mut created("1", "9", "first"));
        plugin.on_dispatch(context(&session), &mut edit("1", "second"));

        let mut unfurl = edit("1", "second");

        plugin.on_dispatch(context(&session), &mut unfurl);

        assert_eq!(unfurl.data["content"], json!("-# first (edited)\nsecond"));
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

        let events = replaced(plugin.on_dispatch(context(&session), &mut bulk));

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

        assert_eq!(
            plugin.on_dispatch(context(&session), &mut delete("1")),
            DispatchFlow::Forward
        );
    }

    #[test]
    fn own_edits_never_reach_the_text_the_edit_box_starts_from() {
        let session = Session {
            user_id: Some(Snowflake(9)),
            ..Session::default()
        };
        let mut plugin = configured(MessageLogger::default(), json!({ "ignore_self": false }));

        plugin.on_dispatch(context(&session), &mut created("1", "9", "first"));

        let mut update = edit("1", "second");

        plugin.on_dispatch(context(&session), &mut update);

        assert_eq!(update.data["content"], json!("second"));
        assert_eq!(plugin.messages[&Snowflake(1)].history.len(), 1);
    }

    #[test]
    fn a_deleted_message_without_text_still_shows_it_was_deleted() {
        let session = Session::default();
        let mut red = red_logger();
        let mut subtext = configured(
            MessageLogger::default(),
            json!({ "deleted_style": "subtext" }),
        );

        red.on_dispatch(context(&session), &mut created("1", "9", ""));
        subtext.on_dispatch(context(&session), &mut created("1", "9", "kept"));

        let red_events = replaced(red.on_dispatch(context(&session), &mut delete("1")));
        let subtext_events = replaced(subtext.on_dispatch(context(&session), &mut delete("1")));

        assert_eq!(
            red_events[0].data["content"],
            json!("```ansi\n\u{1b}[31m(deleted)\u{1b}[0m\n```")
        );
        assert_eq!(
            subtext_events[0].data["content"],
            json!("kept\n-# (deleted)")
        );
    }

    #[test]
    fn edit_marks_can_be_changed() {
        let session = Session::default();
        let mut plugin = configured(
            MessageLogger::default(),
            json!({ "edited_prefix": "was:", "edited_suffix": "" }),
        );

        plugin.on_dispatch(context(&session), &mut created("1", "9", "first"));

        let mut update = edit("1", "second");

        plugin.on_dispatch(context(&session), &mut update);

        assert_eq!(update.data["content"], json!("-# was: first\nsecond"));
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

    #[test]
    fn edit_history_command_lists_every_version() {
        let session = Session::default();
        let mut plugin = logger();
        let id = Snowflake::minted(NOW, 0);

        plugin.on_dispatch(
            context(&session),
            &mut created(&id.to_string(), "9", "first"),
        );
        plugin.on_dispatch(context(&session), &mut edit(&id.to_string(), "second"));

        assert_eq!(
            invoke(&mut plugin, EDIT_HISTORY, id.0).content,
            "**Edit history**\n<t:1765400000:f>\n> first\n<t:1765400000:f>\n> second"
        );
        assert!(
            invoke(&mut plugin, EDIT_HISTORY, 404)
                .content
                .starts_with("Message Logger has not seen")
        );
    }

    #[test]
    fn remove_deleted_takes_the_tombstone_away() {
        let session = Session::default();
        let mut plugin = logger();

        plugin.on_dispatch(context(&session), &mut created("1", "9", "gone"));

        assert!(invoke(&mut plugin, REMOVE_DELETED, 1).dispatches.is_empty());

        plugin.on_dispatch(context(&session), &mut delete("1"));

        let reply = invoke(&mut plugin, REMOVE_DELETED, 1);

        assert_eq!(reply.dispatches.len(), 1);
        assert_eq!(reply.dispatches[0].name, "MESSAGE_DELETE");
        assert_eq!(
            reply.dispatches[0].data,
            json!({ "id": "1", "channel_id": "50", "guild_id": "60" })
        );
        assert!(!plugin.messages.contains_key(&Snowflake(1)));
    }

    #[test]
    fn updates_to_a_kept_deletion_are_dropped() {
        let session = Session::default();
        let mut plugin = logger();

        plugin.on_dispatch(context(&session), &mut created("1", "9", "x"));
        plugin.on_dispatch(context(&session), &mut delete("1"));

        assert_eq!(
            plugin.on_dispatch(context(&session), &mut edit("1", "y")),
            DispatchFlow::Drop
        );
    }

    fn saved(plugin: &mut MessageLogger) -> Option<Value> {
        plugin
            .take_effects()
            .into_iter()
            .rev()
            .find_map(|effect| match effect {
                Effect::Save(document) => Some(document),
                Effect::Notify(_) => None,
            })
    }

    fn message_log(plugin: &mut MessageLogger, channel: u64) -> String {
        let session = Session::default();

        plugin
            .on_chat_command(
                context(&session),
                &ChatInvocation {
                    command: MESSAGE_LOG,
                    channel_id: Snowflake(channel),
                    guild_id: None,
                    options: &[],
                },
            )
            .content
    }

    #[test]
    fn deletions_and_edits_are_saved_and_listed_after_a_relaunch() {
        let session = Session::default();
        let mut plugin = logger();
        let mut first = created("1", "7", "hello");
        let mut second = created("2", "7", "draft");

        first.data["author"]["username"] = json!("alice");
        second.data["attachments"] = json!([{ "filename": "cat.png" }]);

        plugin.on_dispatch(context(&session), &mut first);
        plugin.on_dispatch(context(&session), &mut second);
        plugin.on_dispatch(context(&session), &mut edit("2", "final"));
        plugin.on_dispatch(context(&session), &mut delete("1"));

        let document = saved(&mut plugin).unwrap();

        assert_eq!(document["version"], json!(1));
        assert_eq!(document["log"].as_array().unwrap().len(), 2);
        assert_eq!(document["log"][1]["deleted_at"], json!(NOW.unix_millis));

        let mut relaunched = logger();

        relaunched.restore(&document);

        assert_eq!(
            message_log(&mut relaunched, 50),
            format!(
                "**someone** · edited, sent <t:1420070400:R>\n> draft\n-# replaced {STAMP}\n> final\n-# Attachments: cat.png\n\n**alice** · deleted {STAMP}\n> hello"
            )
        );
        assert_eq!(
            message_log(&mut relaunched, 51),
            "Message Logger has saved no deleted or edited messages for this channel."
        );
    }

    #[test]
    fn the_log_is_capped_and_can_be_turned_off() {
        let session = Session::default();
        let mut plugin = configured(MessageLogger::default(), json!({ "log_size": 1 }));

        for id in ["1", "2"] {
            plugin.on_dispatch(context(&session), &mut created(id, "7", "text"));
            plugin.on_dispatch(context(&session), &mut delete(id));
        }

        let document = saved(&mut plugin).unwrap();

        assert_eq!(document["log"].as_array().unwrap().len(), 1);
        assert_eq!(document["log"][0]["id"], json!("2"));

        let mut silent = configured(MessageLogger::default(), json!({ "log_size": 0 }));

        silent.on_dispatch(context(&session), &mut created("3", "7", "text"));
        silent.on_dispatch(context(&session), &mut delete("3"));

        assert_eq!(saved(&mut silent), None);

        silent.restore(&json!({ "version": 2, "log": [] }));

        assert!(silent.log.is_empty());
    }
}
