use std::collections::BTreeSet;

use serde_json::{Map, Value, json};
use vibecord_plugin_api::{Snowflake, Timestamp};

use super::{CompletionState, RESUME_EXPIRY_MILLIS, Source};
use crate::questify::Questify;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ResumeRecord {
    pub(super) timestamp: i64,
    pub(super) quest_ids: Vec<Snowflake>,
    pub(super) automatic_quest_ids: Vec<Snowflake>,
}

impl CompletionState {
    pub(in crate::questify) fn save_fields(&self) -> (Value, Value) {
        let resume: Map<String, Value> = self
            .resume
            .iter()
            .map(|(account, record)| {
                (
                    account.to_string(),
                    json!({
                        "timestamp": record.timestamp,
                        "quest_ids": record.quest_ids.iter().map(|id| id.to_string()).collect::<Vec<_>>(),
                        "automatic_quest_ids": record
                            .automatic_quest_ids
                            .iter()
                            .map(|id| id.to_string())
                            .collect::<Vec<_>>(),
                    }),
                )
            })
            .collect();
        let rate_limits: Map<String, Value> = self
            .rate_limits
            .iter()
            .map(|(account, until)| (account.to_string(), Value::from(until.unix_millis)))
            .collect();

        (Value::Object(resume), Value::Object(rate_limits))
    }

    pub(in crate::questify) fn restore_fields(&mut self, saved: &Value) {
        self.resume = saved
            .get("resume")
            .and_then(Value::as_object)
            .into_iter()
            .flatten()
            .filter_map(|(account, record)| {
                let account = account.parse().ok()?;
                let timestamp = record.get("timestamp")?.as_i64()?;
                let quest_ids = record
                    .get("quest_ids")?
                    .as_array()?
                    .iter()
                    .filter_map(Snowflake::from_json)
                    .collect();
                let automatic_quest_ids = record
                    .get("automatic_quest_ids")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(Snowflake::from_json)
                    .collect();

                Some((
                    account,
                    ResumeRecord {
                        timestamp,
                        quest_ids,
                        automatic_quest_ids,
                    },
                ))
            })
            .collect();
        self.rate_limits = saved
            .get("rate_limits")
            .and_then(Value::as_object)
            .into_iter()
            .flatten()
            .filter_map(|(account, until)| {
                Some((
                    account.parse().ok()?,
                    Timestamp::from_unix_millis(until.as_i64()?),
                ))
            })
            .collect();
    }
}

impl Questify {
    pub(super) fn restore_resume(&mut self, account: Snowflake, now: Timestamp) {
        let Some(record) = self.completion.resume.remove(&account) else {
            return;
        };

        self.completion.dirty = true;

        if !self.completion.settings.resume_interrupted
            || now.unix_millis - record.timestamp > RESUME_EXPIRY_MILLIS
        {
            return;
        }

        let automatic: BTreeSet<Snowflake> = record.automatic_quest_ids.iter().copied().collect();

        for id in record.quest_ids {
            if self.completion.entries.contains_key(&id) {
                continue;
            }

            let Some(quest) = self.completion.quests.get(&id).cloned() else {
                continue;
            };

            let Some((task, kind)) = self.plan(id, &quest, now).task else {
                continue;
            };
            let source = if automatic.contains(&id) {
                Source::Auto
            } else {
                Source::Resume
            };

            self.create_entry(&quest, id, task, kind, source, now);
        }

        self.sync_resume(now);
    }

    pub(super) fn sync_resume(&mut self, now: Timestamp) {
        let Some(account) = self.completion.account else {
            return;
        };

        if !self.completion.settings.resume_interrupted || self.completion.entries.is_empty() {
            if self.completion.resume.remove(&account).is_some() {
                self.completion.dirty = true;
            }

            return;
        }

        let quest_ids: Vec<Snowflake> = self.completion.entries.keys().copied().collect();
        let automatic_quest_ids: Vec<Snowflake> = self
            .completion
            .entries
            .iter()
            .filter(|(_, entry)| entry.source == Source::Auto)
            .map(|(id, _)| *id)
            .collect();

        let record = ResumeRecord {
            timestamp: now.unix_millis,
            quest_ids,
            automatic_quest_ids,
        };

        if self.completion.resume.get(&account) != Some(&record) {
            self.completion.resume.insert(account, record);
            self.completion.dirty = true;
        }
    }
}
