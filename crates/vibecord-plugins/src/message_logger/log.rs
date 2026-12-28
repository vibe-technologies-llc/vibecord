use std::collections::HashSet;

use serde_json::{Value, json};
use vibecord_plugin_api::{Effect, Snowflake, Timestamp, TimestampStyle};

use super::{LOG_VERSION, MessageLogger, NO_TEXT, author_name};
use crate::markdown;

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

    pub(super) fn forget_logged(&mut self, id: Snowflake) {
        let before = self.log.len();

        self.log.retain(|logged| logged.id != id);

        if self.log.len() != before {
            self.save_log();
        }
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

    pub(super) fn channel_log(&self, channel: Snowflake) -> String {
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
}
