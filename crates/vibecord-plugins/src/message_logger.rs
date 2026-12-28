use std::collections::{HashMap, HashSet, VecDeque};

use http::Method;
use serde_json::{Value, json};
use vibecord_plugin_api::{
    ChatCommand, ChatInvocation, CommandReply, Condition, Dispatch, DispatchFlow, Effect, Fetch,
    Fetched, HookContext, Invocation, MenuIcon, MessageCommand, MessageInvocation, Plugin,
    PluginMeta, PluginSettings, RequestFlow, RequestHead, RestRequest, RestResponse, SettingSpec,
    Snowflake, Timestamp, TimestampStyle,
};
use vibecord_surface::Surface;

use crate::{
    background, bounded::Bounded, local_hide, logged_images::LoggedImages, markdown, routes,
};

const REMOVALS_REMEMBERED: usize = 64;
const EDIT_HISTORY: &str = "Edit History";
const REMOVE_FROM_LOG: &str = "Remove From Log";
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
const LOG_VERSION: u64 = 3;
const FIRST_LOG_VERSION: u64 = 1;
const SECOND_LOG_VERSION: u64 = 2;
const DEFAULT_PAGE_LIMIT: u64 = 50;

const WITH_DELETIONS: &[Condition] = &[Condition::On("log_deletes")];
const WITH_EDITS: &[Condition] = &[Condition::On("log_edits")];

static META: PluginMeta = PluginMeta {
    id: "message-logger",
    name: "Message Logger",
    description: "Keeps deleted messages in view, faint and marked (deleted), and shows the earlier text of edited ones above them, faint, also after Discord restarts. Can save images as they arrive so deleted ones still show.",
    authors: &["vibecord"],
    enabled_by_default: true,
    required: false,
    message_commands: &[
        MessageCommand {
            name: EDIT_HISTORY,
            description: "Lists every version of the message Message Logger saw.",
            icon: Some(MenuIcon::Edit),
        },
        MessageCommand {
            name: REMOVE_FROM_LOG,
            description: "Removes a kept deletion, or an edited message's earlier versions, from view and from the log.",
            icon: Some(MenuIcon::Delete),
        },
    ],
    chat_commands: &[ChatCommand {
        name: MESSAGE_LOG,
        description: "List the deleted and edited messages Message Logger saved for this channel",
        options: &[],
    }],
    settings: &[
        SettingSpec::bool(
            "log_deletes",
            "Keep deleted messages in place, marked as deleted.",
            true,
        ),
        SettingSpec::bool(
            "log_edits",
            "Show the earlier versions of edited messages.",
            true,
        ),
        SettingSpec::bool("ignore_bots", "Do not log messages sent by bots.", false),
        SettingSpec::bool(
            "ignore_own_edits",
            "Do not log edits to your own messages.",
            true,
        ),
        SettingSpec::bool(
            "ignore_own_deletes",
            "Let your own messages go when you delete them.",
            true,
        ),
        SettingSpec::integer(
            "cache_size",
            "How many recent messages to remember.",
            5000,
            100,
            200_000,
        ),
        SettingSpec::integer(
            "log_size",
            "How many deleted or edited messages to keep across launches for /message-log (0 keeps none).",
            500,
            0,
            10_000,
        ),
        SettingSpec::bool(
            "save_images",
            "Save each image as it arrives, so a deleted message still shows its images, also after a restart. Downloads every image the client receives once more and has the client's image hosts pass through vibecord from the next launch.",
            false,
        )
        .requires(WITH_DELETIONS),
        SettingSpec::integer(
            "image_storage_mb",
            "How much disk saved images may take, in megabytes; the oldest go first, those of logged deletions last.",
            256,
            16,
            8192,
        )
        .requires(&[Condition::On("save_images")]),
        SettingSpec::choice(
            "deleted_style",
            "How a deleted message is drawn: a faint line marked (deleted) like an earlier version of an edited one, red text in a code block, or unchanged with a note under it.",
            FAINT_STYLE,
            &[
                (FAINT_STYLE, "Faint"),
                (RED_STYLE, "Red"),
                (SUBTEXT_STYLE, "Subtext"),
            ],
        )
        .requires(WITH_DELETIONS),
        SettingSpec::text(
            "deleted_marker",
            "Replaces the style's own (deleted) note with this text and when the message was deleted (empty keeps the style's note).",
            "",
        )
        .requires(WITH_DELETIONS),
        SettingSpec::text(
            "edited_prefix",
            "Mark in front of each earlier version of an edited message.",
            "",
        )
        .requires(WITH_EDITS),
        SettingSpec::text(
            "edited_suffix",
            "Mark after each earlier version of an edited message.",
            "(edited)",
        )
        .requires(WITH_EDITS),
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
    message: Option<Value>,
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
            "message": self.message,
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
            message: value
                .get("message")
                .filter(|message| message.is_object())
                .cloned(),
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
    ignore_own_edits: bool,
    ignore_own_deletes: bool,
    capacity: usize,
    deleted_style: DeletedStyle,
    deleted_marker: String,
    edited_prefix: String,
    edited_suffix: String,
    messages: HashMap<Snowflake, Remembered>,
    arrival: VecDeque<Snowflake>,
    log_size: usize,
    log: VecDeque<Logged>,
    images: LoggedImages,
    removed_by_client: Bounded<Snowflake, ()>,
    pending: Vec<Effect>,
}

impl Default for MessageLogger {
    fn default() -> Self {
        Self::new(&Surface::default())
    }
}

impl MessageLogger {
    pub fn new(surface: &Surface) -> Self {
        let mut logger = Self {
            log_deletes: true,
            log_edits: true,
            ignore_bots: false,
            ignore_own_edits: true,
            ignore_own_deletes: true,
            capacity: 0,
            deleted_style: DeletedStyle::Faint,
            deleted_marker: String::new(),
            edited_prefix: String::new(),
            edited_suffix: String::new(),
            messages: HashMap::new(),
            arrival: VecDeque::new(),
            log_size: 0,
            log: VecDeque::new(),
            images: LoggedImages::new(surface),
            removed_by_client: Bounded::new(REMOVALS_REMEMBERED),
            pending: Vec::new(),
        };

        logger.configure(&PluginSettings::defaults(META.settings));
        logger
    }

    fn is_deleted(&self, message: Snowflake) -> bool {
        self.messages
            .get(&message)
            .is_some_and(|remembered| remembered.deleted_at.is_some())
            || self
                .log
                .iter()
                .any(|logged| logged.id == message && logged.deleted_at.is_some())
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
    fn deleted_ids(&self) -> HashSet<Snowflake> {
        self.log
            .iter()
            .filter(|logged| logged.deleted_at.is_some())
            .map(|logged| logged.id)
            .chain(
                self.messages
                    .iter()
                    .filter(|(_, remembered)| remembered.deleted_at.is_some())
                    .map(|(id, _)| *id),
            )
            .collect()
    }

    fn save_log(&mut self) {
        self.pending.push(Effect::Save(json!({
            "version": LOG_VERSION,
            "log": self.log.iter().map(Logged::to_json).collect::<Vec<_>>(),
            "images": self.images.to_json(),
        })));
    }

    fn forget_logged(&mut self, id: Snowflake) {
        let before = self.log.len();

        self.log.retain(|logged| logged.id != id);

        if self.log.len() != before {
            self.save_log();
        }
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
            message: Some(remembered.message.clone()),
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
        (self.ignore_bots && is_bot)
            || (self.ignore_own_edits && self.ignore_own_deletes && Self::is_own(context, message))
    }

    fn remember(&mut self, id: Snowflake, message: Value) {
        self.remember_with(
            id,
            Remembered {
                message,
                history: Vec::new(),
                deleted_at: None,
            },
        );
    }

    fn remember_with(&mut self, id: Snowflake, remembered: Remembered) {
        let previous = self.messages.insert(id, remembered);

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

            let saves = self.images.save(&event.data, context.now);

            background::queue(&mut self.pending, saves);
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

        let is_own = self
            .messages
            .get(&id)
            .is_some_and(|remembered| Self::is_own(context, &remembered.message));
        let log_edits = self.log_edits && !(is_own && self.ignore_own_edits);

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
        context: HookContext<'_>,
        id: Snowflake,
        seq: Option<u64>,
        location: &Value,
    ) -> Option<Dispatch> {
        let now = context.now;
        let remembered = self.messages.get(&id)?;

        if remembered.deleted_at.is_some() {
            return None;
        }

        if self.ignore_own_deletes && Self::is_own(context, &remembered.message) {
            self.messages.remove(&id);
            self.arrival.retain(|kept| *kept != id);
            self.forget_logged(id);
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

        Some(Dispatch::new(self.tombstone_event(id), seq, message))
    }

    fn tombstone_event(&self, id: Snowflake) -> &'static str {
        if self.removed_by_client.contains(&id) {
            "MESSAGE_CREATE"
        } else {
            "MESSAGE_UPDATE"
        }
    }

    fn on_delete(&mut self, context: HookContext<'_>, event: &Dispatch) -> DispatchFlow {
        if local_hide::is_local(&event.data) {
            return DispatchFlow::Forward;
        }

        let tombstone = Snowflake::field(&event.data, "id")
            .and_then(|id| self.tombstone(context, id, event.seq, &event.data));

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
            match self.tombstone(context, id, event.seq, &event.data) {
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

    fn changes_of(&self, id: Snowflake) -> Changes {
        let remembered = self.messages.get(&id);
        let logged = self.log.iter().find(|logged| logged.id == id);

        Changes {
            deleted: remembered.is_some_and(|remembered| remembered.deleted_at.is_some())
                || logged.is_some_and(|logged| logged.deleted_at.is_some()),
            edited: remembered.is_some_and(|remembered| !remembered.history.is_empty())
                || logged.is_some_and(|logged| !logged.versions.is_empty()),
        }
    }

    fn remove_from_log(&mut self, invocation: &MessageInvocation<'_>) -> CommandReply {
        let id = invocation.message_id;

        let Changes {
            deleted: is_deleted,
            edited: is_edited,
        } = self.changes_of(id);

        if !is_deleted && !is_edited {
            return CommandReply::text(
                "Message Logger has no deletion or edit of this message to remove.",
            );
        }

        self.forget_logged(id);

        let location = location_of(invocation);

        if is_deleted {
            self.messages.remove(&id);
            self.arrival.retain(|kept| *kept != id);

            let removals = self.images.forget_message(id);

            if !removals.is_empty() {
                background::queue(&mut self.pending, removals);
                self.save_log();
            }

            return CommandReply::quiet().with_dispatch(Dispatch::new(
                "MESSAGE_DELETE",
                None,
                location,
            ));
        }

        if let Some(remembered) = self.messages.get_mut(&id) {
            remembered.history.clear();
        }

        if let Some(message) = invocation.message {
            return CommandReply::quiet().with_dispatch(restored(message.clone(), &location));
        }

        let Some(mut message) = self.messages.get(&id).map(|kept| kept.message.clone()) else {
            return CommandReply::text(
                "Removed the earlier versions from the log; they leave the view when Discord next loads the channel.",
            );
        };

        if let Some(message) = message.as_object_mut() {
            message.remove("reactions");
        }

        CommandReply::fetching_quietly(vec![Fetch::discord(
            Method::GET,
            format!(
                "/channels/{}/messages?around={id}&limit=1",
                invocation.channel_id
            ),
        )])
        .with_dispatch(restored(message, &location))
    }

    fn learn_page(&mut self, context: HookContext<'_>, page: &[Value]) {
        for message in page {
            let Some(id) = Snowflake::field(message, "id") else {
                continue;
            };

            if self.messages.contains_key(&id) {
                continue;
            }

            let logged_edit = self
                .log
                .iter()
                .find(|logged| logged.id == id && logged.deleted_at.is_none());

            match logged_edit {
                Some(logged) => {
                    let mut history = logged.versions.clone();

                    if logged.content != Self::content(message) {
                        history.push(Version {
                            content: logged.content.clone(),
                            replaced_at: context.now,
                        });
                    }

                    self.remember_with(
                        id,
                        Remembered {
                            message: message.clone(),
                            history,
                            deleted_at: None,
                        },
                    );
                }

                None if !self.is_ignored(context, message) => self.remember(id, message.clone()),
                None => {}
            }
        }
    }

    fn recall_deleted(
        &mut self,
        channel: Snowflake,
        window: PageWindow,
        present: &HashSet<Snowflake>,
    ) {
        let recalled: Vec<(Snowflake, Remembered)> = self
            .log
            .iter()
            .filter(|logged| {
                logged.channel == channel
                    && window.contains(logged.id)
                    && !present.contains(&logged.id)
                    && !self.messages.contains_key(&logged.id)
            })
            .filter_map(|logged| {
                Some((
                    logged.id,
                    Remembered {
                        message: logged.message.clone()?,
                        history: logged.versions.clone(),
                        deleted_at: Some(logged.deleted_at?),
                    },
                ))
            })
            .collect();

        for (id, remembered) in recalled {
            self.remember_with(id, remembered);
        }
    }

    fn deleted_on_page(
        &self,
        channel: Snowflake,
        window: PageWindow,
        present: &HashSet<Snowflake>,
    ) -> Vec<Value> {
        self.messages
            .iter()
            .filter(|(id, _)| window.contains(**id) && !present.contains(id))
            .filter(|(_, kept)| Snowflake::field(&kept.message, "channel_id") == Some(channel))
            .filter_map(|(_, kept)| {
                let deleted_at = kept.deleted_at?;
                let mut message = kept.message.clone();

                message["content"] =
                    Value::String(self.deleted(&kept.message, &kept.history, deleted_at));

                Some(message)
            })
            .collect()
    }

    fn show_edits_on_page(&self, context: HookContext<'_>, page: &mut [Value]) {
        for message in page {
            let Some(kept) = Snowflake::field(message, "id").and_then(|id| self.messages.get(&id))
            else {
                continue;
            };

            if kept.history.is_empty()
                || kept.deleted_at.is_some()
                || Self::is_own(context, message)
            {
                continue;
            }

            let content = Self::content(message).to_owned();

            message["content"] = Value::String(self.edited(&content, &kept.history));
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PageWindow {
    lowest: u64,
    above: Option<u64>,
}

impl PageWindow {
    fn of(query: Option<&str>, page: &[Snowflake]) -> Option<Self> {
        let parameter = |key: &str| {
            query?
                .split('&')
                .filter_map(|pair| pair.split_once('='))
                .find(|(name, _)| *name == key)
                .and_then(|(_, value)| value.parse::<u64>().ok())
        };

        let lowest_present = page.iter().map(|id| id.0).min();
        let highest_present = page.iter().map(|id| id.0).max();

        if parameter("around").is_some() {
            return Some(Self {
                lowest: lowest_present?,
                above: Some(highest_present?.saturating_add(1)),
            });
        }

        let limit = parameter("limit").unwrap_or(DEFAULT_PAGE_LIMIT);
        let is_full = u64::try_from(page.len()).unwrap_or(u64::MAX) >= limit;
        let after = parameter("after");

        let lowest = match lowest_present {
            Some(lowest) if is_full => lowest,
            _ => after.map_or(0, |after| after.saturating_add(1)),
        };
        let above = match parameter("before") {
            Some(before) => Some(before),
            None if after.is_some() && is_full => highest_present.map(|id| id.saturating_add(1)),
            None => None,
        };

        Some(Self { lowest, above })
    }

    fn contains(self, id: Snowflake) -> bool {
        id.0 >= self.lowest && self.above.is_none_or(|above| id.0 < above)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Changes {
    deleted: bool,
    edited: bool,
}

fn without_subtext_mark(text: &str) -> String {
    text.trim()
        .strip_prefix(SUBTEXT_MARK.trim_end())
        .unwrap_or(text.trim())
        .trim()
        .to_owned()
}

fn location_of(invocation: &MessageInvocation<'_>) -> Value {
    let mut location = json!({
        "id": invocation.message_id.json(),
        "channel_id": invocation.channel_id.json(),
    });

    if let Some(guild) = invocation.guild_id {
        location["guild_id"] = guild.json();
    }

    location
}

fn restored(mut message: Value, location: &Value) -> Dispatch {
    if let (Some(message), Some(location)) = (message.as_object_mut(), location.as_object()) {
        for (key, value) in location {
            message.insert(key.clone(), value.clone());
        }
    }

    Dispatch::new("MESSAGE_UPDATE", None, message)
}

impl Plugin for MessageLogger {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn configure(&mut self, settings: &PluginSettings) {
        self.log_deletes = settings.bool("log_deletes");
        self.log_edits = settings.bool("log_edits");
        self.ignore_bots = settings.bool("ignore_bots");
        self.ignore_own_edits = settings.bool("ignore_own_edits");
        self.ignore_own_deletes = settings.bool("ignore_own_deletes");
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

        let deleted = self.deleted_ids();
        let removals = self.images.configure(
            settings.bool("save_images"),
            settings.integer("image_storage_mb"),
            |message| deleted.contains(&message),
        );
        let evicted = !removals.is_empty();

        background::queue(&mut self.pending, removals);

        if self.trim_log() || evicted {
            self.save_log();
        }
    }

    fn restore(&mut self, saved: &Value) {
        let version = saved.get("version").and_then(Value::as_u64);

        if !matches!(
            version,
            Some(FIRST_LOG_VERSION | SECOND_LOG_VERSION | LOG_VERSION)
        ) {
            return;
        }

        self.images.restore(saved.get("images"));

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

    fn intercept_hosts(&self) -> Vec<String> {
        self.images.intercept_hosts()
    }

    fn wants_request_target(&self, head: &RequestHead) -> bool {
        self.log_deletes && routes::is_message_delete(head)
    }

    fn on_request_target(&mut self, _context: HookContext<'_>, head: &mut RequestHead) {
        if let Some(id) = routes::message_of(head) {
            self.removed_by_client.insert(id, ());
        }
    }

    fn wants_request(&self, head: &RequestHead) -> bool {
        self.images
            .wants_request(head, |message| self.is_deleted(message))
    }

    fn on_request(&mut self, _context: HookContext<'_>, request: &mut RestRequest) -> RequestFlow {
        match self.images.serve(&request.head) {
            Some(read) => RequestFlow::Fetch(vec![read]),
            None => RequestFlow::Forward,
        }
    }

    fn on_request_fetched(
        &mut self,
        _context: HookContext<'_>,
        request: &mut RestRequest,
        fetched: &[Fetched],
    ) -> RequestFlow {
        self.images
            .answer(&request.head, fetched)
            .map_or(RequestFlow::Forward, RequestFlow::Respond)
    }

    fn on_background_fetched(
        &mut self,
        _context: HookContext<'_>,
        fetched: &[Fetched],
    ) -> Vec<Dispatch> {
        let deleted = self.deleted_ids();

        if let Some(removals) = self
            .images
            .on_saved(fetched, |message| deleted.contains(&message))
        {
            background::queue(&mut self.pending, removals);
            self.save_log();
        }

        Vec::new()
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

    fn wants_response(&self, head: &RequestHead) -> bool {
        (self.log_deletes || self.log_edits) && routes::is_message_list(head)
    }

    fn on_response(
        &mut self,
        context: HookContext<'_>,
        head: &RequestHead,
        response: &mut RestResponse,
    ) {
        let Some(channel) = routes::channel_of(head) else {
            return;
        };
        let Some(Value::Array(page)) = response.body.as_mut() else {
            return;
        };

        if response.status != 200 {
            return;
        }

        self.learn_page(context, page);

        if self.log_edits {
            self.show_edits_on_page(context, page);
        }

        let ids: Vec<Snowflake> = page
            .iter()
            .filter_map(|message| Snowflake::field(message, "id"))
            .collect();

        let Some(window) = PageWindow::of(head.query.as_deref(), &ids) else {
            return;
        };

        if !self.log_deletes {
            return;
        }

        let present: HashSet<Snowflake> = ids.into_iter().collect();

        self.recall_deleted(channel, window, &present);

        let recalled = self.deleted_on_page(channel, window, &present);

        if recalled.is_empty() {
            return;
        }

        page.extend(recalled);
        page.sort_by_key(|message| {
            std::cmp::Reverse(Snowflake::field(message, "id").unwrap_or(Snowflake(0)))
        });
    }

    fn menu_commands(&self, message: Snowflake) -> Vec<&'static str> {
        let changes = self.changes_of(message);

        let mut commands = Vec::new();

        if changes.edited || changes.deleted {
            commands.push(EDIT_HISTORY);
            commands.push(REMOVE_FROM_LOG);
        }

        commands
    }

    fn wants_command_target(&self, command: &str, message: Snowflake) -> bool {
        command == REMOVE_FROM_LOG
            && !self.changes_of(message).deleted
            && !self.messages.contains_key(&message)
    }

    fn on_fetched(
        &mut self,
        _context: HookContext<'_>,
        invocation: Invocation<'_>,
        fetched: &[Fetched],
    ) -> CommandReply {
        let Invocation::Message(invocation) = invocation else {
            return CommandReply::quiet();
        };

        let changed_since = self
            .messages
            .get(&invocation.message_id)
            .is_none_or(|kept| kept.deleted_at.is_some() || !kept.history.is_empty());

        if changed_since {
            return CommandReply::quiet();
        }

        let current = fetched
            .first()
            .and_then(Fetched::success_json)
            .and_then(|page| {
                page.as_array()?
                    .iter()
                    .find(|message| Snowflake::field(message, "id") == Some(invocation.message_id))
                    .cloned()
            });

        match current {
            Some(message) => {
                CommandReply::quiet().with_dispatch(restored(message, &location_of(&invocation)))
            }

            None => CommandReply::quiet(),
        }
    }

    fn on_message_command(
        &mut self,
        _context: HookContext<'_>,
        invocation: &MessageInvocation<'_>,
    ) -> CommandReply {
        match invocation.command {
            EDIT_HISTORY => CommandReply::text(self.history_report(invocation.message_id)),
            REMOVE_FROM_LOG => self.remove_from_log(invocation),
            _ => CommandReply::default(),
        }
    }
}

#[cfg(test)]
mod tests {
    use vibecord_plugin_api::{FetchResponse, Session};

    use super::*;
    use crate::testing::{NOW, configured, context, fetches, head, saved};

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

    #[test]
    fn a_local_hide_is_not_taken_for_a_deletion() {
        let session = Session::default();
        let mut plugin = logger();
        let mut hidden = local_hide::deletion(&MessageInvocation {
            command: "Hide Message",
            message_id: Snowflake(1),
            channel_id: Snowflake(50),
            guild_id: None,
            message: None,
        });

        plugin.on_dispatch(context(&session), &mut created("1", "7", "hello"));

        assert_eq!(
            plugin.on_dispatch(context(&session), &mut hidden),
            DispatchFlow::Forward
        );
        assert_eq!(saved(&mut plugin), None);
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
    fn own_edits_can_be_logged_while_own_deletions_go() {
        let session = Session {
            user_id: Some(Snowflake(9)),
            ..Session::default()
        };
        let mut plugin = configured(
            MessageLogger::default(),
            json!({ "ignore_own_edits": false }),
        );

        plugin.on_dispatch(context(&session), &mut created("1", "9", "first"));
        plugin.on_dispatch(context(&session), &mut edit("1", "second"));

        assert_eq!(saved(&mut plugin).unwrap()["log"][0]["id"], json!("1"));
        assert_eq!(
            plugin.on_dispatch(context(&session), &mut delete("1")),
            DispatchFlow::Forward
        );
        assert!(!plugin.messages.contains_key(&Snowflake(1)));
        assert_eq!(saved(&mut plugin).unwrap()["log"], json!([]));
    }

    #[test]
    fn own_deletions_can_be_kept_while_own_edits_go_unlogged() {
        let session = Session {
            user_id: Some(Snowflake(9)),
            ..Session::default()
        };
        let mut plugin = configured(
            MessageLogger::default(),
            json!({ "ignore_own_deletes": false }),
        );

        plugin.on_dispatch(context(&session), &mut created("1", "9", "first"));
        plugin.on_dispatch(context(&session), &mut edit("1", "second"));

        assert!(plugin.messages[&Snowflake(1)].history.is_empty());

        let events = replaced(plugin.on_dispatch(context(&session), &mut delete("1")));

        assert_eq!(events[0].data["content"], json!("-# second (deleted)"));
    }

    #[test]
    fn a_message_the_client_deleted_itself_comes_back_as_a_new_one() {
        let session = Session {
            user_id: Some(Snowflake(9)),
            ..Session::default()
        };
        let mut plugin = configured(
            MessageLogger::default(),
            json!({ "ignore_own_deletes": false }),
        );
        let mut own_delete = head(Method::DELETE, "/api/v9/channels/5/messages/1");

        plugin.on_dispatch(context(&session), &mut created("1", "9", "first"));
        plugin.on_dispatch(context(&session), &mut created("2", "7", "second"));

        assert!(plugin.wants_request_target(&own_delete));
        assert!(!plugin.wants_request_target(&head(Method::GET, "/api/v9/channels/5/messages/1")));

        plugin.on_request_target(context(&session), &mut own_delete);

        let own = replaced(plugin.on_dispatch(context(&session), &mut delete("1")));
        let other = replaced(plugin.on_dispatch(context(&session), &mut delete("2")));

        assert_eq!(own[0].name, "MESSAGE_CREATE");
        assert_eq!(own[0].data["content"], json!("-# first (deleted)"));
        assert_eq!(other[0].name, "MESSAGE_UPDATE");
    }

    #[test]
    fn own_edits_never_reach_the_text_the_edit_box_starts_from() {
        let session = Session {
            user_id: Some(Snowflake(9)),
            ..Session::default()
        };
        let mut plugin = configured(
            MessageLogger::default(),
            json!({ "ignore_own_edits": false, "ignore_own_deletes": false }),
        );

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
    fn the_menu_offers_its_entries_only_for_logged_messages() {
        let session = Session::default();
        let mut plugin = logger();

        plugin.on_dispatch(context(&session), &mut created("1", "9", "first"));
        plugin.on_dispatch(context(&session), &mut created("2", "9", "untouched"));
        plugin.on_dispatch(context(&session), &mut edit("1", "second"));
        plugin.on_dispatch(context(&session), &mut created("3", "9", "gone"));
        plugin.on_dispatch(context(&session), &mut delete("3"));

        assert_eq!(
            plugin.menu_commands(Snowflake(1)),
            [EDIT_HISTORY, REMOVE_FROM_LOG]
        );
        assert_eq!(
            plugin.menu_commands(Snowflake(3)),
            [EDIT_HISTORY, REMOVE_FROM_LOG]
        );
        assert!(plugin.menu_commands(Snowflake(2)).is_empty());
        assert!(plugin.menu_commands(Snowflake(404)).is_empty());
    }

    #[test]
    fn remove_from_log_takes_the_tombstone_away() {
        let session = Session::default();
        let mut plugin = logger();

        plugin.on_dispatch(context(&session), &mut created("1", "9", "gone"));

        assert!(
            invoke(&mut plugin, REMOVE_FROM_LOG, 1)
                .dispatches
                .is_empty()
        );

        plugin.on_dispatch(context(&session), &mut delete("1"));

        let reply = invoke(&mut plugin, REMOVE_FROM_LOG, 1);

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

        assert_eq!(document["version"], json!(3));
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

        silent.restore(&json!({ "version": 99, "log": [{ "id": "1", "channel_id": "50" }] }));

        assert!(silent.log.is_empty());
    }

    fn message(id: &str, author: &str, content: &str) -> Value {
        json!({ "id": id, "channel_id": "50", "author": { "id": author }, "content": content })
    }

    fn page(plugin: &mut MessageLogger, query: Option<&str>, messages: Vec<Value>) -> Vec<Value> {
        let session = Session::default();
        let mut listing = head(Method::GET, "/api/v9/channels/50/messages");
        let mut response = RestResponse {
            status: 200,
            body: Some(Value::Array(messages)),
        };

        listing.query = query.map(str::to_owned);

        assert!(plugin.wants_response(&listing));

        plugin.on_response(context(&session), &listing, &mut response);

        match response.body {
            Some(Value::Array(messages)) => messages,
            other => panic!("expected a page, got {other:?}"),
        }
    }

    fn ids(messages: &[Value]) -> Vec<&str> {
        messages
            .iter()
            .map(|message| message["id"].as_str().unwrap())
            .collect()
    }

    fn relaunched_with(build: impl FnOnce(&mut MessageLogger)) -> MessageLogger {
        let mut plugin = logger();

        build(&mut plugin);

        let document = saved(&mut plugin).unwrap();
        let mut relaunched = logger();

        relaunched.restore(&document);
        relaunched
    }

    #[test]
    fn a_deletion_comes_back_in_its_place_after_a_relaunch() {
        let session = Session::default();
        let mut relaunched = relaunched_with(|plugin| {
            plugin.on_dispatch(context(&session), &mut created("20", "9", "gone"));
            plugin.on_dispatch(context(&session), &mut delete("20"));
        });

        let latest = page(
            &mut relaunched,
            Some("limit=50"),
            vec![message("30", "9", "after"), message("10", "9", "before")],
        );

        assert_eq!(ids(&latest), ["30", "20", "10"]);
        assert_eq!(latest[1]["content"], json!("-# gone (deleted)"));
        assert_eq!(latest[1]["author"]["id"], json!("9"));
        assert_eq!(
            relaunched.on_dispatch(context(&session), &mut edit("20", "back")),
            DispatchFlow::Drop
        );
    }

    #[test]
    fn a_deletion_shows_only_on_the_page_that_covers_it() {
        let session = Session::default();
        let mut relaunched = relaunched_with(|plugin| {
            plugin.on_dispatch(context(&session), &mut created("5", "9", "old"));
            plugin.on_dispatch(context(&session), &mut delete("5"));
        });

        let full = page(
            &mut relaunched,
            Some("limit=2"),
            vec![message("30", "9", "a"), message("10", "9", "b")],
        );
        let older = page(
            &mut relaunched,
            Some("before=10&limit=2"),
            vec![message("3", "9", "c")],
        );
        let elsewhere = page(
            &mut relaunched,
            Some("after=30&limit=2"),
            vec![message("31", "9", "d")],
        );

        assert_eq!(ids(&full), ["30", "10"]);
        assert_eq!(ids(&older), ["5", "3"]);
        assert_eq!(ids(&elsewhere), ["31"]);
    }

    #[test]
    fn an_edit_keeps_its_earlier_versions_after_a_relaunch() {
        let session = Session::default();
        let mut relaunched = relaunched_with(|plugin| {
            plugin.on_dispatch(context(&session), &mut created("1", "9", "first"));
            plugin.on_dispatch(context(&session), &mut edit("1", "second"));
        });

        let latest = page(&mut relaunched, None, vec![message("1", "9", "third")]);

        assert_eq!(
            latest[0]["content"],
            json!("-# first (edited)\n-# second (edited)\nthird")
        );

        let mut update = edit("1", "fourth");

        relaunched.on_dispatch(context(&session), &mut update);

        assert_eq!(
            update.data["content"],
            json!("-# first (edited)\n-# second (edited)\n-# third (edited)\nfourth")
        );
    }

    #[test]
    fn messages_loaded_from_history_are_kept_when_deleted() {
        let session = Session::default();
        let mut plugin = logger();

        page(&mut plugin, None, vec![message("1", "9", "older")]);

        let events = replaced(plugin.on_dispatch(context(&session), &mut delete("1")));

        assert_eq!(events[0].data["content"], json!("-# older (deleted)"));
    }

    #[test]
    fn remove_from_log_forgets_a_recalled_deletion() {
        let session = Session::default();
        let mut relaunched = relaunched_with(|plugin| {
            plugin.on_dispatch(context(&session), &mut created("20", "9", "gone"));
            plugin.on_dispatch(context(&session), &mut delete("20"));
        });

        let reply = invoke(&mut relaunched, REMOVE_FROM_LOG, 20);

        assert_eq!(reply.dispatches[0].name, "MESSAGE_DELETE");
        assert_eq!(saved(&mut relaunched).unwrap()["log"], json!([]));
        assert_eq!(
            ids(&page(&mut relaunched, None, vec![message("30", "9", "x")])),
            ["30"]
        );
    }

    #[test]
    fn remove_from_log_restores_an_edited_message_as_it_is_now() {
        let session = Session::default();
        let mut plugin = logger();

        plugin.on_dispatch(context(&session), &mut created("1", "9", "first"));
        plugin.on_dispatch(context(&session), &mut edit("1", "second"));

        let reply = invoke(&mut plugin, REMOVE_FROM_LOG, 1);

        assert_eq!(reply.dispatches[0].name, "MESSAGE_UPDATE");
        assert_eq!(reply.dispatches[0].data["content"], json!("second"));
        assert_eq!(reply.dispatches[0].data["guild_id"], json!("60"));
        assert_eq!(saved(&mut plugin).unwrap()["log"], json!([]));
        assert_eq!(
            page(&mut plugin, None, vec![message("1", "9", "second")])[0]["content"],
            json!("second")
        );

        let mut update = edit("1", "third");

        plugin.on_dispatch(context(&session), &mut update);

        assert_eq!(update.data["content"], json!("-# second (edited)\nthird"));
    }

    #[test]
    fn remove_from_log_asks_discord_only_for_an_edit_it_does_not_remember() {
        let session = Session::default();
        let mut plugin = logger();

        plugin.on_dispatch(context(&session), &mut created("1", "9", "gone"));
        plugin.on_dispatch(context(&session), &mut delete("1"));
        plugin.on_dispatch(context(&session), &mut created("2", "9", "first"));
        plugin.on_dispatch(context(&session), &mut edit("2", "second"));

        let relaunched = relaunched_with(|plugin| {
            plugin.on_dispatch(context(&session), &mut created("2", "9", "first"));
            plugin.on_dispatch(context(&session), &mut edit("2", "second"));
        });

        assert!(!plugin.wants_command_target(REMOVE_FROM_LOG, Snowflake(1)));
        assert!(!plugin.wants_command_target(REMOVE_FROM_LOG, Snowflake(2)));
        assert!(!relaunched.wants_command_target(EDIT_HISTORY, Snowflake(2)));
        assert!(relaunched.wants_command_target(REMOVE_FROM_LOG, Snowflake(2)));
    }

    #[test]
    fn a_removed_edit_shows_at_once_and_then_as_discord_has_it() {
        let session = Session::default();
        let mut plugin = logger();
        let mut loaded = message("1", "9", "first");

        loaded["reactions"] = json!([{ "count": 1 }]);
        page(&mut plugin, None, vec![loaded]);
        plugin.on_dispatch(context(&session), &mut edit("1", "second"));

        let reply = invoke(&mut plugin, REMOVE_FROM_LOG, 1);
        let invocation = Invocation::Message(MessageInvocation {
            command: REMOVE_FROM_LOG,
            message_id: Snowflake(1),
            channel_id: Snowflake(50),
            guild_id: None,
            message: None,
        });
        let current = [Fetched {
            fetch: reply.fetches[0].clone(),
            result: Ok(FetchResponse {
                status: 200,
                content_type: Some("application/json".to_owned()),
                body: json!([message("1", "9", "third")]).to_string().into(),
            }),
        }];

        let corrected = plugin.on_fetched(context(&session), invocation, &current);

        assert!(reply.quiet && reply.is_deferred());
        assert_eq!(reply.dispatches[0].data["content"], json!("second"));
        assert_eq!(reply.dispatches[0].data.get("reactions"), None);
        assert!(corrected.quiet && !corrected.is_deferred());
        assert_eq!(corrected.dispatches[0].data["content"], json!("third"));

        plugin.on_dispatch(context(&session), &mut edit("1", "fourth"));

        let late = plugin.on_fetched(context(&session), invocation, &current);

        assert!(late.quiet && late.dispatches.is_empty());
    }

    #[test]
    fn a_first_version_log_is_kept_without_bringing_deletions_back() {
        let mut plugin = logger();

        plugin.restore(&json!({
            "version": 1,
            "log": [{
                "id": "20",
                "channel_id": "50",
                "author": "alice",
                "content": "gone",
                "attachments": [],
                "versions": [],
                "deleted_at": NOW.unix_millis,
            }],
        }));

        assert_eq!(plugin.log.len(), 1);
        assert_eq!(
            ids(&page(&mut plugin, None, vec![message("30", "9", "x")])),
            ["30"]
        );
        assert!(message_log(&mut plugin, 50).contains("> gone"));
    }

    #[test]
    fn page_windows_follow_the_query() {
        let page_of = |ids: &[u64]| ids.iter().copied().map(Snowflake).collect::<Vec<_>>();

        assert_eq!(
            PageWindow::of(None, &page_of(&[30, 10])),
            Some(PageWindow {
                lowest: 0,
                above: None
            })
        );
        assert_eq!(
            PageWindow::of(Some("limit=2"), &page_of(&[30, 10])),
            Some(PageWindow {
                lowest: 10,
                above: None
            })
        );
        assert_eq!(
            PageWindow::of(Some("before=10&limit=2"), &page_of(&[9, 8])),
            Some(PageWindow {
                lowest: 8,
                above: Some(10)
            })
        );
        assert_eq!(
            PageWindow::of(Some("after=30&limit=2"), &page_of(&[32, 31])),
            Some(PageWindow {
                lowest: 31,
                above: Some(33)
            })
        );
        assert_eq!(
            PageWindow::of(Some("around=20&limit=3"), &page_of(&[21, 20, 19])),
            Some(PageWindow {
                lowest: 19,
                above: Some(22)
            })
        );
        assert_eq!(PageWindow::of(Some("around=20"), &[]), None);
    }

    #[test]
    fn saved_images_keep_showing_for_deleted_messages_after_a_relaunch() {
        let session = Session::default();
        let mut plugin = configured(
            MessageLogger::default(),
            json!({ "save_images": true, "image_storage_mb": 16 }),
        );
        let mut photo = created("1", "9", "look");

        photo.data["attachments"] = json!([{
            "id": "77",
            "filename": "cat.png",
            "size": 1000,
            "content_type": "image/png",
            "url": "https://cdn.discordapp.com/attachments/50/77/cat.png?ex=1",
        }]);

        plugin.on_dispatch(context(&session), &mut photo);

        let downloads = fetches(&mut plugin);

        assert_eq!(plugin.intercept_hosts().len(), 2);
        assert_eq!(downloads[0].store.as_deref(), Some("77"));

        plugin.on_background_fetched(
            context(&session),
            &[Fetched {
                fetch: downloads[0].clone(),
                result: Ok(vibecord_plugin_api::FetchResponse {
                    status: 200,
                    content_type: Some("image/png".into()),
                    body: Vec::new(),
                }),
            }],
        );

        let image = RequestHead {
            method: Method::GET,
            host: "media.discordapp.net".into(),
            path: "/attachments/50/77/cat.png".into(),
            query: Some("format=webp".into()),
        };

        assert!(!plugin.wants_request(&image));

        plugin.on_dispatch(context(&session), &mut delete("1"));

        assert!(plugin.wants_request(&image));

        let document = saved(&mut plugin).unwrap();
        let mut relaunched = configured(MessageLogger::default(), json!({ "save_images": true }));

        relaunched.restore(&document);

        assert!(relaunched.wants_request(&image));
        assert!(matches!(
            relaunched.on_request(
                context(&session),
                &mut RestRequest {
                    head: image.clone(),
                    body: None,
                },
            ),
            RequestFlow::Fetch(_)
        ));

        invoke(&mut relaunched, REMOVE_FROM_LOG, 1);

        let removals = fetches(&mut relaunched);

        assert_eq!(
            removals,
            vec![vibecord_plugin_api::Fetch::stored(Method::DELETE, "77")]
        );
        assert!(!relaunched.wants_request(&image));
    }
}
