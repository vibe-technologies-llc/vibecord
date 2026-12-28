mod commands;
mod dispatch;
mod log;

#[cfg(test)]
mod tests;

use std::collections::{HashMap, HashSet, VecDeque};

use serde_json::Value;
use vibecord_plugin_api::{
    ChatCommand, ChatInvocation, CommandReply, Condition, Dispatch, DispatchFlow, Effect, Fetched,
    HookContext, Invocation, MenuIcon, MessageCommand, MessageInvocation, Plugin, PluginMeta,
    PluginSettings, RequestFlow, RequestHead, RestRequest, RestResponse, SettingSpec, Snowflake,
    Timestamp,
};
use vibecord_surface::Surface;

use self::{
    commands::{location_of, restored},
    dispatch::PageWindow,
    log::{Logged, Version},
};
use crate::{background, bounded::Bounded, logged_images::LoggedImages, routes};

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
