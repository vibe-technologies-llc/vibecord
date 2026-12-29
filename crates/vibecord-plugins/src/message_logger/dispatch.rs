use std::collections::HashSet;

use serde_json::{Value, json};
use vibecord_plugin_api::{
    Dispatch, DispatchFlow, HookContext, Snowflake, Timestamp, TimestampStyle,
};

use super::{
    ANSI_RED, ANSI_RESET, DEFAULT_PAGE_LIMIT, DELETED_NOTE, DeletedStyle, EXPIRY_EVERY_MILLIS,
    MessageLogger, NO_TEXT, Remembered, SEPARATOR, Version,
};
use crate::{background, local_hide, markdown};

pub(super) fn is_expired(moment: Timestamp, now: Timestamp, keep_millis: i64) -> bool {
    moment.unix_millis <= now.unix_millis.saturating_sub(keep_millis)
}

impl MessageLogger {
    pub(super) fn is_ignored(&self, context: HookContext<'_>, message: &Value) -> bool {
        if self.scope.excludes(context, message) {
            return true;
        }

        let author = message.get("author");
        let is_bot = author
            .and_then(|author| author.get("bot"))
            .and_then(Value::as_bool)
            == Some(true);
        (self.ignore_bots && is_bot)
            || (self.ignore_own_edits && self.ignore_own_deletes && Self::is_own(context, message))
    }

    pub(super) fn remember(&mut self, id: Snowflake, message: Value) {
        self.remember_with(
            id,
            Remembered {
                message,
                history: Vec::new(),
                deleted_at: None,
            },
        );
    }

    pub(super) fn remember_with(&mut self, id: Snowflake, remembered: Remembered) {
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

    pub(super) fn content(message: &Value) -> &str {
        message
            .get("content")
            .and_then(Value::as_str)
            .unwrap_or_default()
    }

    pub(super) fn earlier_versions(&self, history: &[Version]) -> Vec<String> {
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

    pub(super) fn edited(&self, content: &str, history: &[Version]) -> String {
        let mut lines = self.earlier_versions(history);

        lines.push(content.to_owned());
        lines.retain(|line| !line.is_empty());
        lines.join("\n")
    }

    pub(super) fn deleted(
        &self,
        message: &Value,
        history: &[Version],
        deleted_at: Timestamp,
    ) -> String {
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

    pub(super) fn faint_deleted(&self, content: &str) -> Option<String> {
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

    pub(super) fn is_own(context: HookContext<'_>, message: &Value) -> bool {
        message
            .get("author")
            .and_then(|author| Snowflake::field(author, "id"))
            .is_some_and(|id| context.session.is_self(id))
    }

    fn lets_deletion_go(&self, context: HookContext<'_>, message: &Value) -> bool {
        self.ignore_own_deletes && Self::is_own(context, message)
    }

    pub(super) fn on_create(&mut self, context: HookContext<'_>, event: &Dispatch) -> DispatchFlow {
        if let Some(id) = Snowflake::field(&event.data, "id")
            && !self.is_ignored(context, &event.data)
        {
            self.remember(id, event.data.clone());

            let saves = self.images.save(&event.data, context.now);

            background::queue(&mut self.pending, saves);
        }

        DispatchFlow::Forward
    }

    pub(super) fn on_update(
        &mut self,
        context: HookContext<'_>,
        event: &mut Dispatch,
    ) -> DispatchFlow {
        let Some(id) = Snowflake::field(&event.data, "id") else {
            return DispatchFlow::Forward;
        };

        if self.scrubbing.contains(&id) {
            self.forget_message(id);
            return DispatchFlow::Forward;
        }

        let Some(new_content) = event
            .data
            .get("content")
            .and_then(Value::as_str)
            .map(str::to_owned)
        else {
            return DispatchFlow::Forward;
        };

        let kept = self.messages.get(&id);
        let is_own = kept.is_some_and(|remembered| Self::is_own(context, &remembered.message));
        let excluded = kept.is_some_and(|remembered| {
            remembered.deleted_at.is_none() && self.scope.excludes(context, &remembered.message)
        });

        let log_edits = self.log_edits && !excluded && !(is_own && self.ignore_own_edits);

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

    pub(super) fn tombstone(
        &mut self,
        context: HookContext<'_>,
        id: Snowflake,
        seq: Option<u64>,
        location: &Value,
    ) -> Option<Dispatch> {
        let now = context.now;

        if self.scrubbing.contains(&id) {
            self.forget_message(id);
            return None;
        }

        let remembered = self.messages.get(&id)?;

        if remembered.deleted_at.is_some() {
            return None;
        }

        let let_go = self.lets_deletion_go(context, &remembered.message)
            || self.scope.excludes(context, &remembered.message);

        if let_go {
            self.forget_message(id);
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

    pub(super) fn forget_message(&mut self, id: Snowflake) {
        self.messages.remove(&id);
        self.arrival.retain(|kept| *kept != id);

        let removals = self.images.forget_message(id);
        let lost_images = !removals.is_empty();

        background::queue(&mut self.pending, removals);

        if !self.forget_logged(id) && lost_images {
            self.save_log();
        }
    }

    pub(super) fn expire(&mut self, now: Timestamp) {
        let Some(keep) = self.keep_millis else {
            return;
        };

        let recently = self
            .expired_at
            .is_some_and(|at| now.unix_millis - at.unix_millis < EXPIRY_EVERY_MILLIS);

        if recently {
            return;
        }

        self.expired_at = Some(now);

        let old = |moment: Timestamp| is_expired(moment, now, keep);

        let mut gone: HashSet<Snowflake> = self
            .log
            .iter()
            .filter(|logged| logged.logged_at().is_some_and(old))
            .map(|logged| logged.id)
            .collect();

        gone.extend(
            self.messages
                .iter()
                .filter(|(_, kept)| kept.deleted_at.is_some_and(old))
                .map(|(id, _)| *id),
        );

        for kept in self.messages.values_mut() {
            kept.history.retain(|version| !old(version.replaced_at));
        }

        for id in gone {
            if self.is_deleted(id) {
                self.forget_message(id);
            } else {
                self.forget_logged(id);
            }
        }
    }

    pub(super) fn tombstone_event(&self, id: Snowflake) -> &'static str {
        if self.removed_by_client.contains(&id) {
            "MESSAGE_CREATE"
        } else {
            "MESSAGE_UPDATE"
        }
    }

    pub(super) fn on_delete(&mut self, context: HookContext<'_>, event: &Dispatch) -> DispatchFlow {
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

    pub(super) fn on_delete_bulk(
        &mut self,
        context: HookContext<'_>,
        event: &Dispatch,
    ) -> DispatchFlow {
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

    pub(super) fn learn_page(&mut self, context: HookContext<'_>, page: &[Value]) {
        for message in page {
            let Some(id) = Snowflake::field(message, "id") else {
                continue;
            };

            if self.messages.contains_key(&id) {
                continue;
            }

            let lets_edits_go = self.ignore_own_edits && Self::is_own(context, message);
            let logged_edit = self
                .log
                .iter()
                .find(|logged| !lets_edits_go && logged.id == id && logged.deleted_at.is_none());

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

    pub(super) fn recall_deleted(
        &mut self,
        context: HookContext<'_>,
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
                let message = logged.message.as_ref()?;

                if self.lets_deletion_go(context, message) {
                    return None;
                }

                Some((
                    logged.id,
                    Remembered {
                        message: message.clone(),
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

    pub(super) fn deleted_on_page(
        &self,
        context: HookContext<'_>,
        channel: Snowflake,
        window: PageWindow,
        present: &HashSet<Snowflake>,
    ) -> Vec<Value> {
        self.messages
            .iter()
            .filter(|(id, _)| window.contains(**id) && !present.contains(id))
            .filter(|(_, kept)| Snowflake::field(&kept.message, "channel_id") == Some(channel))
            .filter(|(_, kept)| !self.lets_deletion_go(context, &kept.message))
            .filter_map(|(_, kept)| {
                let deleted_at = kept.deleted_at?;
                let mut message = kept.message.clone();

                message["content"] =
                    Value::String(self.deleted(&kept.message, &kept.history, deleted_at));

                Some(message)
            })
            .collect()
    }

    pub(super) fn show_edits_on_page(&self, context: HookContext<'_>, page: &mut [Value]) {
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
pub(super) struct PageWindow {
    pub(super) lowest: u64,
    pub(super) above: Option<u64>,
}

impl PageWindow {
    pub(super) fn of(query: Option<&str>, page: &[Snowflake]) -> Option<Self> {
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

    pub(super) fn contains(self, id: Snowflake) -> bool {
        id.0 >= self.lowest && self.above.is_none_or(|above| id.0 < above)
    }
}
