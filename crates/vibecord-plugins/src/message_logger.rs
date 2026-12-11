use std::collections::{HashMap, VecDeque};

use serde_json::{Value, json};
use vibecord_plugin_api::{
    CommandReply, Dispatch, DispatchFlow, HookContext, MessageCommand, MessageInvocation, Plugin,
    PluginMeta, PluginSettings, SettingKind, SettingSpec, Snowflake, Timestamp, TimestampStyle,
};

use crate::markdown;

const EDIT_HISTORY: &str = "Edit History";
const REMOVE_DELETED: &str = "Remove Deleted";
const RED_STYLE: &str = "red";
const SUBTEXT_STYLE: &str = "subtext";
const SUBTEXT_MARK: &str = "-# ";
const ANSI_RED: &str = "\u{1b}[31m";
const ANSI_RESET: &str = "\u{1b}[0m";
const SEPARATOR: &str = " · ";

static META: PluginMeta = PluginMeta {
    id: "message-logger",
    name: "MessageLogger",
    description: "Keeps deleted messages visible in red and shows the earlier text of edited ones.",
    authors: &["vibecord"],
    enabled_by_default: true,
    message_commands: &[
        MessageCommand {
            name: EDIT_HISTORY,
            description: "Lists every version of the message MessageLogger saw.",
        },
        MessageCommand {
            name: REMOVE_DELETED,
            description: "Removes a deleted message that MessageLogger kept in view.",
        },
    ],
    chat_commands: &[],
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
            key: "deleted_style",
            description: "How a deleted message is drawn: red text, or unchanged with a note under it.",
            kind: SettingKind::Choice {
                default: RED_STYLE,
                options: &[RED_STYLE, SUBTEXT_STYLE],
            },
        },
        SettingSpec {
            key: "deleted_marker",
            description: "Note under a deleted message, followed by when it was deleted.",
            kind: SettingKind::Text {
                default: "🗑️ Deleted",
            },
        },
        SettingSpec {
            key: "edited_prefix",
            description: "Mark in front of each earlier version of an edited message.",
            kind: SettingKind::Text { default: "✏️" },
        },
    ],
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DeletedStyle {
    Red,
    Subtext,
}

struct Version {
    content: String,
    replaced_at: Timestamp,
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
    messages: HashMap<Snowflake, Remembered>,
    arrival: VecDeque<Snowflake>,
}

impl Default for MessageLogger {
    fn default() -> Self {
        let mut logger = Self {
            log_deletes: true,
            log_edits: true,
            ignore_bots: false,
            ignore_self: true,
            capacity: 0,
            deleted_style: DeletedStyle::Red,
            deleted_marker: String::new(),
            edited_prefix: String::new(),
            messages: HashMap::new(),
            arrival: VecDeque::new(),
        };

        logger.configure(&PluginSettings::defaults(META.settings));
        logger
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

    fn history_lines(&self, history: &[Version]) -> Vec<String> {
        if !self.log_edits {
            return Vec::new();
        }

        history
            .iter()
            .map(|version| {
                let text = if version.content.trim().is_empty() {
                    "*(no text)*".to_owned()
                } else {
                    version.content.clone()
                };
                let stamped = format!(
                    "{} {text}{SEPARATOR}{}",
                    self.edited_prefix,
                    version.replaced_at.markdown(TimestampStyle::Relative)
                );

                markdown::subtext(stamped.trim_start())
            })
            .collect()
    }

    fn edited(&self, content: &str, history: &[Version]) -> String {
        let mut lines = vec![content.to_owned()];

        lines.extend(self.history_lines(history));
        lines.retain(|line| !line.is_empty());
        lines.join("\n")
    }

    fn deleted(&self, message: &Value, history: &[Version], deleted_at: Timestamp) -> String {
        let content = Self::content(message);
        let mut lines = Vec::new();

        match self.deleted_style {
            DeletedStyle::Red if !content.trim().is_empty() => {
                let readable = markdown::readable_mentions(content, message);
                let red: Vec<String> = markdown::escape_fences(&readable)
                    .lines()
                    .map(|line| format!("{ANSI_RED}{line}{ANSI_RESET}"))
                    .collect();

                lines.push(format!("```ansi\n{}\n```", red.join("\n")));
            }
            _ if !content.is_empty() => lines.push(content.to_owned()),
            _ => {}
        }

        lines.extend(self.history_lines(history));
        lines.push(markdown::subtext(&format!(
            "{}{SEPARATOR}{}",
            self.deleted_marker,
            deleted_at.markdown(TimestampStyle::Relative)
        )));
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

        if log_edits && old_content != new_content {
            remembered.history.push(Version {
                content: old_content,
                replaced_at: context.now,
            });
        }

        remembered.message = event.data.clone();

        let Some(remembered) = self.messages.get(&id) else {
            return DispatchFlow::Forward;
        };

        if log_edits && !remembered.history.is_empty() {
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
            return "MessageLogger has not seen this message change since Discord started."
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
                "🗑️ Deleted {}",
                deleted_at.markdown(TimestampStyle::ShortDateTime)
            ));
        }

        if remembered.history.is_empty() && remembered.deleted_at.is_none() {
            sections.push("-# Not edited while MessageLogger watched.".to_owned());
        }

        sections.join("\n")
    }

    fn version_section(content: &str, written_at: Timestamp) -> String {
        let quoted = if content.trim().is_empty() {
            "> *(no text)*".to_owned()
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
            _ => DeletedStyle::Red,
        };
        self.deleted_marker = without_subtext_mark(settings.text("deleted_marker"));
        self.edited_prefix = without_subtext_mark(settings.text("edited_prefix"));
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
    fn deleted_message_turns_red_with_a_timed_note() {
        let session = Session::default();
        let mut plugin = logger();

        plugin.on_dispatch(context(&session), &mut created("1", "9", "hello\nworld"));

        let events = replaced(plugin.on_dispatch(context(&session), &mut delete("1")));

        assert_eq!(events.len(), 1);
        assert_eq!(events[0].name, "MESSAGE_UPDATE");
        assert_eq!(events[0].seq, Some(3));
        assert_eq!(
            events[0].data["content"],
            json!(format!(
                "```ansi\n\u{1b}[31mhello\u{1b}[0m\n\u{1b}[31mworld\u{1b}[0m\n```\n-# 🗑️ Deleted · {STAMP}"
            ))
        );
        assert_eq!(events[0].data["channel_id"], json!("50"));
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
        let mut plugin = logger();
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

        assert_eq!(
            second.data["content"],
            json!(format!("second\n-# ✏️ first · {STAMP}"))
        );

        let mut third = edit("1", "third\nline");

        plugin.on_dispatch(context(&session), &mut third);

        assert_eq!(
            third.data["content"],
            json!(format!(
                "third\nline\n-# ✏️ first · {STAMP}\n-# ✏️ second · {STAMP}"
            ))
        );

        let events = replaced(plugin.on_dispatch(context(&session), &mut delete("1")));

        assert_eq!(
            events[0].data["content"],
            json!(format!(
                "```ansi\n\u{1b}[31mthird\u{1b}[0m\n\u{1b}[31mline\u{1b}[0m\n```\n-# ✏️ first · {STAMP}\n-# ✏️ second · {STAMP}\n-# 🗑️ Deleted · {STAMP}"
            ))
        );
    }

    #[test]
    fn multi_line_earlier_versions_stay_subtext() {
        let session = Session::default();
        let mut plugin = logger();

        plugin.on_dispatch(context(&session), &mut created("1", "9", "a\nb"));

        let mut update = edit("1", "c");

        plugin.on_dispatch(context(&session), &mut update);

        assert_eq!(
            update.data["content"],
            json!(format!("c\n-# ✏️ a\n-# b · {STAMP}"))
        );
    }

    #[test]
    fn unchanged_updates_keep_the_history_visible() {
        let session = Session::default();
        let mut plugin = logger();

        plugin.on_dispatch(context(&session), &mut created("1", "9", "first"));
        plugin.on_dispatch(context(&session), &mut edit("1", "second"));

        let mut unfurl = edit("1", "second");

        plugin.on_dispatch(context(&session), &mut unfurl);

        assert_eq!(
            unfurl.data["content"],
            json!(format!("second\n-# ✏️ first · {STAMP}"))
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
                .starts_with("MessageLogger has not seen")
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
}
