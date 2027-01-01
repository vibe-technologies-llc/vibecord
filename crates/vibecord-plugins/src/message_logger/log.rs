use std::{collections::HashSet, ops::Range};

use serde_json::{Value, json};
use vibecord_plugin_api::{ChatInvocation, Effect, Snowflake, Timestamp, TimestampStyle};

use super::{LOG_VERSION, MessageLogger, NO_TEXT, author_name};
use crate::markdown;

pub(super) const MAX_ANSWER: usize = 4000;
const FOOTER_RESERVE: usize = 100;
const ENTRY_GAP: &str = "\n\n";

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Version {
    pub(super) content: String,
    pub(super) replaced_at: Timestamp,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Logged {
    pub(super) id: Snowflake,
    pub(super) channel: Snowflake,
    pub(super) author: String,
    pub(super) content: String,
    pub(super) attachments: Vec<String>,
    pub(super) versions: Vec<Version>,
    pub(super) deleted_at: Option<Timestamp>,
    pub(super) message: Option<Value>,
}

impl Logged {
    pub(super) fn to_json(&self) -> Value {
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

    pub(super) fn from_json(value: &Value) -> Option<Self> {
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

impl MessageLogger {
    pub(super) fn deleted_ids(&self) -> HashSet<Snowflake> {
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

    pub(super) fn save_log(&mut self) {
        self.pending.push(Effect::Save(json!({
            "version": LOG_VERSION,
            "log": self.log.iter().map(Logged::to_json).collect::<Vec<_>>(),
            "images": self.images.to_json(),
        })));
    }

    pub(super) fn forget_logged(&mut self, id: Snowflake) -> bool {
        let before = self.log.len();

        self.log.retain(|logged| logged.id != id);

        let forgot = self.log.len() != before;

        if forgot {
            self.save_log();
        }

        forgot
    }

    pub(super) fn trim_log(&mut self) -> bool {
        let before = self.log.len();

        while self.log.len() > self.log_size {
            self.log.pop_front();
        }

        self.log.len() != before
    }

    pub(super) fn record(&mut self, id: Snowflake) {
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

    pub(super) fn log_page(&self, query: &Query) -> String {
        let budget = MAX_ANSWER - FOOTER_RESERVE;
        let entries: Vec<String> = self
            .log
            .iter()
            .rev()
            .filter(|logged| query.matches(logged))
            .map(|logged| clip(logged.listing(query.channel.is_none()), budget))
            .collect();

        if entries.is_empty() {
            return match query.channel {
                Some(_) => {
                    "Message Logger has saved no deleted or edited messages for this channel."
                }

                None => "Message Logger has saved no deleted or edited messages.",
            }
            .to_owned();
        }

        let pages = paginate(&entries, budget);

        let Some(page) = query.page.checked_sub(1).and_then(|index| pages.get(index)) else {
            return format!("There are only {} pages.", pages.len());
        };

        let mut answer = entries[page.clone()].join(ENTRY_GAP);

        if pages.len() > 1 {
            let left = entries.len() - page.end;

            answer.push_str(ENTRY_GAP);
            answer.push_str(&markdown::subtext(&format!(
                "Page {} of {} · {left} older left",
                query.page,
                pages.len()
            )));
        }

        answer
    }
}

impl Logged {
    pub(super) fn logged_at(&self) -> Option<Timestamp> {
        self.deleted_at
            .or_else(|| self.versions.last().map(|version| version.replaced_at))
    }

    fn author_id(&self) -> Option<Snowflake> {
        self.message
            .as_ref()?
            .get("author")
            .and_then(|author| Snowflake::field(author, "id"))
    }

    fn listing(&self, with_channel: bool) -> String {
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
        let mut heading = match self.deleted_at {
            Some(at) => format!(
                "**{}** · deleted {}",
                self.author,
                at.markdown(TimestampStyle::Relative)
            ),
            None => format!(
                "**{}** · edited, sent {}",
                self.author,
                self.id.created_at().markdown(TimestampStyle::Relative)
            ),
        };

        if with_channel {
            heading.push_str(&format!(" · <#{}>", self.channel));
        }

        let mut lines = vec![heading];

        for version in &self.versions {
            lines.push(quote(&version.content));
            lines.push(markdown::subtext(&format!(
                "replaced {}",
                version.replaced_at.markdown(TimestampStyle::Relative)
            )));
        }

        lines.push(quote(&self.content));

        if !self.attachments.is_empty() {
            lines.push(markdown::subtext(&format!(
                "Attachments: {}",
                self.attachments.join(", ")
            )));
        }

        lines.join("\n")
    }
}

pub(super) struct Query {
    channel: Option<Snowflake>,
    user: Option<Snowflake>,
    page: usize,
}

impl Query {
    pub(super) fn of(invocation: &ChatInvocation<'_>) -> Self {
        let everywhere = invocation.bool("everywhere") == Some(true);

        Self {
            channel: (!everywhere).then_some(invocation.channel_id),
            user: invocation.user("user"),
            page: invocation
                .integer("page")
                .map_or(1, |page| usize::try_from(page).unwrap_or(0)),
        }
    }

    fn matches(&self, logged: &Logged) -> bool {
        self.channel.is_none_or(|channel| logged.channel == channel)
            && self
                .user
                .is_none_or(|user| logged.author_id() == Some(user))
    }
}

fn clip(entry: String, budget: usize) -> String {
    if entry.chars().count() <= budget {
        return entry;
    }

    let mut clipped: String = entry.chars().take(budget.saturating_sub(1)).collect();

    clipped.push('…');
    clipped
}

fn paginate(entries: &[String], budget: usize) -> Vec<Range<usize>> {
    let mut pages = Vec::new();
    let mut start = 0;
    let mut length = 0;

    for (index, entry) in entries.iter().enumerate() {
        let added = entry.chars().count() + ENTRY_GAP.len();

        if index > start && length + added > budget + ENTRY_GAP.len() {
            pages.push(start..index);
            start = index;
            length = 0;
        }

        length += added;
    }

    pages.push(start..entries.len());
    pages
}
