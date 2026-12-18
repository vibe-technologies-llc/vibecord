use vibecord_plugin_api::{Snowflake, Timestamp, TimestampStyle};

use super::{Entry, EntryStatus, Kind, Phase};
use crate::questify::{Questify, model::Quest};

const SECONDS_PER_MINUTE: u64 = 60;
const SECONDS_PER_HOUR: u64 = 3600;
const MAX_LISTED: usize = 15;

pub(super) fn duration(seconds: f64) -> String {
    let total = seconds.max(0.0).ceil() as u64;
    let hours = total / SECONDS_PER_HOUR;
    let minutes = total % SECONDS_PER_HOUR / SECONDS_PER_MINUTE;
    let rest = total % SECONDS_PER_MINUTE;

    match (hours, minutes) {
        (0, 0) => format!("{rest} s"),
        (0, _) if rest == 0 => format!("{minutes} min"),
        (0, _) => format!("{minutes} min {rest} s"),
        _ => format!("{hours} h {minutes:02} min"),
    }
}

fn activity(kind: Kind) -> &'static str {
    match kind {
        Kind::Watch => "watching the video",
        Kind::Play => "playing",
        Kind::Achievement => "reaching the achievement",
    }
}

fn progress_line(entry: &Entry) -> String {
    let target = entry.task.target;
    let done = entry.progress.unwrap_or(0.0).clamp(0.0, target.max(0.0));

    match (&entry.phase, target > 0.0) {
        (Phase::Achievement(_), _) | (_, false) => activity(entry.kind).to_owned(),

        _ => format!(
            "{}, {} of {} ({:.0}%)",
            activity(entry.kind),
            duration(done),
            duration(target),
            done / target * 100.0
        ),
    }
}

impl Questify {
    fn quest_name(&self, id: Snowflake) -> String {
        self.completion.quests.get(&id).map_or_else(
            || format!("Quest {id}"),
            |quest| Quest(quest).display_name().to_owned(),
        )
    }

    fn listed<'a>(
        &self,
        ids: impl Iterator<Item = &'a Snowflake>,
        line: impl Fn(Snowflake) -> String,
    ) -> Vec<String> {
        let ids: Vec<Snowflake> = ids.copied().collect();
        let mut lines: Vec<String> = ids.iter().take(MAX_LISTED).map(|id| line(*id)).collect();

        if ids.len() > MAX_LISTED {
            lines.push(format!("- and {} more", ids.len() - MAX_LISTED));
        }

        lines
    }

    pub(in crate::questify) fn status_report(&self, now: Timestamp) -> String {
        let settings = &self.completion.settings;

        if !settings.any() {
            return "Auto-enrol and auto-complete are both off, so Questify accepts and completes nothing. Turn on **Auto enroll quests** or **Auto complete quests** in Questify's settings.".to_owned();
        }

        let running: Vec<(&Snowflake, &Entry)> = self
            .completion
            .entries
            .iter()
            .filter(|(_, entry)| entry.status == EntryStatus::Running)
            .collect();
        let queued: Vec<Snowflake> = self
            .completion
            .queue
            .iter()
            .copied()
            .filter(|id| self.completion.entries.contains_key(id))
            .collect();
        let accepting: Vec<Snowflake> = self
            .completion
            .batch_in_flight
            .into_iter()
            .chain(self.completion.batch.iter().copied())
            .collect();

        let mut sections = Vec::new();

        if !running.is_empty() {
            let lines = self.listed(running.iter().map(|(id, _)| *id), |id| {
                let entry = &self.completion.entries[&id];

                format!("- {}: {}", self.quest_name(id), progress_line(entry))
            });

            sections.push(format!("**Auto-completing now**\n{}", lines.join("\n")));
        }

        if !queued.is_empty() {
            let mut heading = "**Waiting to start**".to_owned();

            if let Some(until) = self.completion.stagger_until.filter(|until| *until > now) {
                heading.push_str(&format!(
                    " (the next starts {})",
                    until.markdown(TimestampStyle::Relative)
                ));
            }

            let lines = self.listed(queued.iter(), |id| {
                let entry = &self.completion.entries[&id];

                format!("- {}: {}", self.quest_name(id), activity(entry.kind))
            });

            sections.push(format!("{heading}\n{}", lines.join("\n")));
        }

        if !accepting.is_empty() {
            let lines = self.listed(accepting.iter(), |id| format!("- {}", self.quest_name(id)));

            sections.push(format!("**About to accept**\n{}", lines.join("\n")));
        }

        if let Some(account) = self.completion.account
            && let Some(until) = self
                .completion
                .rate_limits
                .get(&account)
                .filter(|until| **until > now)
        {
            sections.push(format!(
                "Discord paused accepting quests until {}.",
                until.markdown(TimestampStyle::Relative)
            ));
        }

        if sections.is_empty() {
            sections.push(self.idle_report());
        }

        sections.extend(self.console_report(now));

        sections.join("\n\n")
    }

    fn console_report(&self, now: Timestamp) -> Option<String> {
        let held_back: Vec<Snowflake> = self
            .completion
            .quests
            .iter()
            .filter(|(id, quest)| self.lacks_console(**id, quest, now))
            .map(|(id, _)| *id)
            .collect();

        if held_back.is_empty() {
            return None;
        }

        let lines = self.listed(held_back.iter(), |id| format!("- {}", self.quest_name(id)));

        Some(format!(
            "**Left alone: no account linked for that console**\n{}",
            lines.join("\n")
        ))
    }

    fn idle_report(&self) -> String {
        let settings = &self.completion.settings;

        if self.completion.quests.is_empty() {
            return "Questify has not seen your quests yet. Open the Quests page, or wait for the next check.".to_owned();
        }

        let open = self
            .completion
            .quests
            .values()
            .map(Quest)
            .filter(|quest| !quest.is_completed() && !quest.is_claimed())
            .count();

        let doing = match (settings.enrol, settings.complete) {
            (true, true) => "accept or auto-complete",
            (true, false) => "accept",
            _ => "auto-complete",
        };

        format!(
            "Nothing is running. Of the {} quests Discord lists, {open} are not completed yet, and none is one Questify may {doing} with the rewards and tasks ticked in its settings.",
            self.completion.quests.len()
        )
    }
}

#[cfg(test)]
mod tests {
    use super::duration;

    #[test]
    fn durations_read_in_the_largest_units() {
        assert_eq!(duration(0.0), "0 s");
        assert_eq!(duration(42.2), "43 s");
        assert_eq!(duration(900.0), "15 min");
        assert_eq!(duration(930.0), "15 min 30 s");
        assert_eq!(duration(3_900.0), "1 h 05 min");
    }
}
