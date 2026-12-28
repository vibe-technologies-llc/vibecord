use std::collections::{HashMap, HashSet, VecDeque};

use http::Method;
use serde_json::{Value, json};
use vibecord_plugin_api::{
    ChatInvocation, CommandReply, Fetch, FetchError, FetchTarget, Fetched, HookContext, Snowflake,
    Timestamp,
};

use super::{
    LOG_VERSION, MESSAGE_LOG_CLEAR, MESSAGE_LOG_EXPORT, MESSAGE_LOG_IMPORT, MessageLogger,
    dispatch::is_expired,
    is_supported_version,
    log::{Logged, Version},
};

pub(super) const FILE_OPTION: &str = "file";

const PLUGIN_FOLDER: &str = "plugins/message-logger";
const EXPORT_TAG_PREFIX: &str = "export:";
const IMPORT_TAG: &str = "import";
const JSON_CONTENT_TYPE: &str = "application/json";
const JSON_EXTENSION: &str = ".json";
const NOT_FOUND: u16 = 404;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum ExportOutcome {
    Empty,
    Saved { count: usize, file: String },
    NoFileStore,
    Failed { file: String },
}

impl ExportOutcome {
    pub(super) fn answer(&self) -> String {
        match self {
            Self::Empty => "Message Logger has no saved messages to export.".to_owned(),

            Self::Saved { count, file } => format!(
                "Exported {count} {} to `{PLUGIN_FOLDER}/{file}` in vibecord's data folder.\n-# This file is not encrypted, holds other people's messages, and stays until you delete it (/{MESSAGE_LOG_CLEAR} does not remove it).",
                plural(*count, "message", "messages")
            ),

            Self::NoFileStore => {
                "Could not export the log: no directory for plugins' files is configured."
                    .to_owned()
            }

            Self::Failed { file } => {
                format!("Could not write `{PLUGIN_FOLDER}/{file}` in vibecord's data folder.")
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct MergeCounts {
    pub(super) added: usize,
    pub(super) merged: usize,
    pub(super) unreadable: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ImportSummary {
    pub(super) file: String,
    pub(super) added: usize,
    pub(super) merged: usize,
    pub(super) unreadable: usize,
    pub(super) not_kept: usize,
    pub(super) changed: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum ImportOutcome {
    LogDisabled,
    MissingFileName,
    InvalidFileName { file: String },
    NoFileStore,
    NotFound { file: String },
    ReadFailed { file: String },
    NotJson { file: String },
    UnsupportedVersion { file: String, found: Option<u64> },
    InvalidLog { file: String },
    Imported(ImportSummary),
}

impl ImportOutcome {
    pub(super) fn answer(&self) -> String {
        match self {
            Self::LogDisabled => {
                "Message Logger's log is off (`log_size` is 0), so nothing can be imported."
                    .to_owned()
            }

            Self::MissingFileName => "Give the name of the log file to import.".to_owned(),

            Self::InvalidFileName { file } => format!(
                "`{file}` is not a plain file name; put the file directly in `{PLUGIN_FOLDER}/` in vibecord's data folder and pass only its name."
            ),

            Self::NoFileStore => {
                "Could not read the log file: no directory for plugins' files is configured."
                    .to_owned()
            }

            Self::NotFound { file } => format!(
                "Could not find `{PLUGIN_FOLDER}/{file}` in vibecord's data folder. Put the file there and run `/{MESSAGE_LOG_IMPORT}` again."
            ),

            Self::ReadFailed { file } => {
                format!("Could not read `{PLUGIN_FOLDER}/{file}` in vibecord's data folder.")
            }

            Self::NotJson { file } => {
                format!("`{PLUGIN_FOLDER}/{file}` is not valid JSON.")
            }

            Self::UnsupportedVersion {
                file,
                found: Some(version),
            } => format!(
                "`{PLUGIN_FOLDER}/{file}` has log version {version}, which this version of vibecord cannot import."
            ),

            Self::UnsupportedVersion { file, found: None } => {
                format!("`{PLUGIN_FOLDER}/{file}` has no supported log version.")
            }

            Self::InvalidLog { file } => {
                format!("`{PLUGIN_FOLDER}/{file}` does not contain a `log` list.")
            }

            Self::Imported(summary) => {
                let heading = if summary.changed {
                    format!("Imported `{PLUGIN_FOLDER}/{}`", summary.file)
                } else {
                    format!(
                        "Imported `{PLUGIN_FOLDER}/{}` (nothing changed)",
                        summary.file
                    )
                };

                format!(
                    "{heading}: {} added, {} merged, {} unreadable, {} not kept because of `log_size` or `keep_minutes`.\n-# Imported deletions show when their channel is next loaded.",
                    summary.added, summary.merged, summary.unreadable, summary.not_kept
                )
            }
        }
    }
}

fn plural<'a>(count: usize, singular: &'a str, plural: &'a str) -> &'a str {
    if count == 1 { singular } else { plural }
}

fn export_file_name(now: Timestamp) -> String {
    format!("message-log-{}.json", now.unix_millis)
}

fn import_file_name(raw: &str) -> Option<String> {
    let trimmed = raw.trim();

    if trimmed.is_empty() {
        return None;
    }

    if trimmed.ends_with(JSON_EXTENSION) {
        Some(trimmed.to_owned())
    } else {
        Some(format!("{trimmed}{JSON_EXTENSION}"))
    }
}

fn stored_key(fetch: &Fetch) -> String {
    match &fetch.target {
        FetchTarget::Stored { key } => key.clone(),
        _ => String::new(),
    }
}

fn sanitize_message(entry: &mut Logged) {
    let valid = entry.message.as_ref().is_some_and(|message| {
        Snowflake::field(message, "id") == Some(entry.id)
            && Snowflake::field(message, "channel_id") == Some(entry.channel)
    });

    if !valid {
        entry.message = None;
    }
}

fn earlier(first: Option<Timestamp>, second: Option<Timestamp>) -> Option<Timestamp> {
    match (first, second) {
        (Some(a), Some(b)) => Some(if a.unix_millis <= b.unix_millis { a } else { b }),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    }
}

fn merge_versions(existing: &mut Vec<Version>, incoming: Vec<Version>) {
    for version in incoming {
        if !existing.contains(&version) {
            existing.push(version);
        }
    }

    existing.sort_by_key(|version| version.replaced_at.unix_millis);
}

fn merge_entry(local: &mut Logged, incoming: Logged) {
    if local.message.is_none() {
        local.message = incoming.message;
    }

    local.deleted_at = earlier(local.deleted_at, incoming.deleted_at);
    merge_versions(&mut local.versions, incoming.versions);
}

pub(super) fn merge_log(log: &mut VecDeque<Logged>, incoming: &[Value]) -> MergeCounts {
    let initial_count = log.len();
    let mut positions: HashMap<Snowflake, usize> = log
        .iter()
        .enumerate()
        .map(|(index, entry)| (entry.id, index))
        .collect();
    let mut merged_ids = HashSet::new();
    let mut added = 0;
    let mut merged = 0;
    let mut unreadable = 0;

    for value in incoming {
        let Some(mut entry) = Logged::from_json(value) else {
            unreadable += 1;
            continue;
        };

        sanitize_message(&mut entry);

        match positions.get(&entry.id).copied() {
            Some(index) => {
                let id = entry.id;

                merge_entry(&mut log[index], entry);

                if index < initial_count && merged_ids.insert(id) {
                    merged += 1;
                }
            }

            None => {
                let mut versions = Vec::with_capacity(entry.versions.len());

                merge_versions(&mut versions, entry.versions);
                entry.versions = versions;

                let index = log.len();

                positions.insert(entry.id, index);
                log.push_back(entry);
                added += 1;
            }
        }
    }

    log.make_contiguous()
        .sort_by_key(|entry| entry.logged_at().map(|moment| moment.unix_millis));

    MergeCounts {
        added,
        merged,
        unreadable,
    }
}

fn finish_export(fetched: &[Fetched]) -> ExportOutcome {
    let Some(item) = fetched
        .iter()
        .find(|item| item.fetch.tag.starts_with(EXPORT_TAG_PREFIX))
    else {
        return ExportOutcome::Failed {
            file: String::new(),
        };
    };

    let file = stored_key(&item.fetch);
    let count = item
        .fetch
        .tag
        .strip_prefix(EXPORT_TAG_PREFIX)
        .and_then(|value| value.parse().ok())
        .unwrap_or(0);

    match &item.result {
        Ok(response) if response.is_success() => ExportOutcome::Saved { count, file },
        Err(FetchError::NoFileStore) => ExportOutcome::NoFileStore,
        Ok(_) | Err(_) => ExportOutcome::Failed { file },
    }
}

impl MessageLogger {
    pub(super) fn start_export(&self, context: HookContext<'_>) -> CommandReply {
        if self.log.is_empty() {
            return CommandReply::text(ExportOutcome::Empty.answer());
        }

        let file = export_file_name(context.now);
        let count = self.log.len();
        let payload = json!({
            "version": LOG_VERSION,
            "log": self.log.iter().map(Logged::to_json).collect::<Vec<_>>(),
        });
        let data = payload.to_string().into_bytes();

        CommandReply::fetching(vec![
            Fetch::stored(Method::PUT, file)
                .bytes(JSON_CONTENT_TYPE, data)
                .tagged(format!("{EXPORT_TAG_PREFIX}{count}")),
        ])
    }

    pub(super) fn start_import(&self, invocation: &ChatInvocation<'_>) -> CommandReply {
        if self.log_size == 0 {
            return CommandReply::text(ImportOutcome::LogDisabled.answer());
        }

        let Some(file) = invocation.text(FILE_OPTION).and_then(import_file_name) else {
            return CommandReply::text(ImportOutcome::MissingFileName.answer());
        };

        CommandReply::fetching(vec![Fetch::stored(Method::GET, file).tagged(IMPORT_TAG)])
    }

    pub(super) fn finish_transfer(
        &mut self,
        context: HookContext<'_>,
        invocation: &ChatInvocation<'_>,
        fetched: &[Fetched],
    ) -> CommandReply {
        match invocation.command {
            MESSAGE_LOG_EXPORT => CommandReply::text(finish_export(fetched).answer()),

            MESSAGE_LOG_IMPORT => {
                CommandReply::text(self.finish_import(context.now, fetched).answer())
            }

            _ => CommandReply::quiet(),
        }
    }

    fn finish_import(&mut self, now: Timestamp, fetched: &[Fetched]) -> ImportOutcome {
        if self.log_size == 0 {
            return ImportOutcome::LogDisabled;
        }

        let Some(item) = Fetched::tagged(fetched, IMPORT_TAG) else {
            return ImportOutcome::ReadFailed {
                file: String::new(),
            };
        };
        let file = stored_key(&item.fetch);

        let response = match &item.result {
            Ok(response) if response.status == NOT_FOUND => {
                return ImportOutcome::NotFound { file };
            }

            Ok(response) if response.is_success() => response,
            Ok(_) => return ImportOutcome::ReadFailed { file },

            Err(FetchError::InvalidStoreKey { .. }) => {
                return ImportOutcome::InvalidFileName { file };
            }

            Err(FetchError::NoFileStore) => return ImportOutcome::NoFileStore,
            Err(_) => return ImportOutcome::ReadFailed { file },
        };

        let Ok(document) = serde_json::from_slice::<Value>(&response.body) else {
            return ImportOutcome::NotJson { file };
        };
        let version = document.get("version").and_then(Value::as_u64);

        if !version.is_some_and(is_supported_version) {
            return ImportOutcome::UnsupportedVersion {
                file,
                found: version,
            };
        }

        let Some(entries) = document.get("log").and_then(Value::as_array) else {
            return ImportOutcome::InvalidLog { file };
        };

        let before = self.log.clone();
        let counts = merge_log(&mut self.log, entries);
        let before_limits = self.log.len();

        self.trim_log();

        if let Some(keep) = self.keep_millis {
            self.log.retain(|logged| {
                !logged
                    .logged_at()
                    .is_some_and(|moment| is_expired(moment, now, keep))
            });
            self.expired_at = Some(now);
        }

        let not_kept = before_limits.saturating_sub(self.log.len());
        let changed = self.log != before;

        if changed {
            self.save_log();
        }

        ImportOutcome::Imported(ImportSummary {
            file,
            added: counts.added,
            merged: counts.merged,
            unreadable: counts.unreadable,
            not_kept,
            changed,
        })
    }
}
