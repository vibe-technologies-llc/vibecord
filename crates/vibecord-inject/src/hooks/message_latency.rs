use std::{
    collections::HashMap,
    sync::atomic::{AtomicU32, Ordering},
    time::{Duration, Instant},
};

use parking_lot::Mutex;
use serde_json::Value;
use vibecord_control::{Request, Response, known::message_latency};

use super::{
    control_feed::{Answer, Due, Pace, Schedule, Source, nudge, settle_owed_redraw},
    main_thread, plugin_switches,
};

const FIXED_MUTED_COLOUR: u32 = 0x9d9e_a5ff;
const RETRY_AFTER: Duration = Duration::from_secs(1);
const DRAWN_PACE: Pace = Pace {
    fresh_for: Duration::from_millis(100),
    retry_after: RETRY_AFTER,
};
const PENDING_PACE: Pace = Pace {
    fresh_for: Duration::from_millis(20),
    retry_after: RETRY_AFTER,
};
const WATCH_PACE: Pace = Pace {
    fresh_for: Duration::from_millis(500),
    retry_after: RETRY_AFTER,
};
const CACHED_KEPT: usize = 50_000;
const ASK_AT_MOST: usize = 100;
const DRAWN_KEPT: usize = 2_000;
const TENTHS_PER_SECOND: u64 = 10;
const TENTHS_PER_MINUTE: u64 = 600;
const SECONDS_PER_MINUTE: u64 = 60;

#[derive(Default)]
struct Known {
    epoch: u64,
    latencies: HashMap<u64, Option<u64>>,
    pending: Vec<u64>,
    asked: Vec<u64>,
    drawn: HashMap<u64, Option<u64>>,
    schedule: Schedule,
}

struct MessageLatencies;

static KNOWN: Mutex<Option<Known>> = Mutex::new(None);
static MESSAGE_LATENCIES: MessageLatencies = MessageLatencies;
static MUTED_COLOUR: AtomicU32 = AtomicU32::new(0);

impl Known {
    fn pace(&self) -> Pace {
        if self.pending.is_empty() {
            DRAWN_PACE
        } else {
            PENDING_PACE
        }
    }

    fn is_chat_watched(&self) -> bool {
        !self.drawn.is_empty()
    }

    fn due(&self, can_redraw: bool, now: Instant) -> Option<Due> {
        if self.schedule.is_asking() {
            return None;
        }

        let watched = (can_redraw && self.is_chat_watched())
            .then(|| self.schedule.rests_until(WATCH_PACE).unwrap_or(now));

        self.schedule
            .due_at(self.pace(), now)
            .into_iter()
            .chain(watched)
            .min()
            .map(Due::calmly)
    }

    fn want_message(&mut self, message: u64) -> bool {
        if self.latencies.contains_key(&message)
            || self.pending.contains(&message)
            || self.asked.contains(&message)
        {
            return false;
        }

        self.pending.push(message);

        self.pending.len() == 1
    }

    fn drew(&mut self, message: u64) -> Option<u64> {
        let latency = self.latencies.get(&message).copied().flatten();

        if self.drawn.len() >= DRAWN_KEPT && !self.drawn.contains_key(&message) {
            self.drawn.clear();
        }

        self.drawn.insert(message, latency);

        latency
    }

    fn take_question(&mut self) -> Vec<u64> {
        let take = self.pending.len().min(ASK_AT_MOST);

        self.pending.drain(..take).collect()
    }

    fn learn(&mut self, answer: &Value, now: Instant) -> bool {
        let asked = std::mem::take(&mut self.asked);

        self.schedule.answered(now);

        let Some(epoch) = answer.get("epoch").and_then(Value::as_u64) else {
            let had_marks = self.drawn.values().any(Option::is_some);

            self.epoch = 0;
            self.latencies.clear();
            self.pending.clear();

            for drawn in self.drawn.values_mut() {
                *drawn = None;
            }

            return had_marks;
        };

        let epoch_changed = self.epoch != 0 && self.epoch != epoch;

        if epoch_changed {
            self.latencies.clear();

            let requeue: Vec<u64> = self
                .drawn
                .keys()
                .copied()
                .filter(|id| !asked.contains(id) && !self.pending.contains(id))
                .take(ASK_AT_MOST)
                .collect();

            self.pending.extend(requeue);

            if !self.pending.is_empty() {
                self.schedule.want();
            }
        }

        self.epoch = epoch;

        if self.latencies.len() > CACHED_KEPT {
            self.latencies.clear();
        }

        let answered: HashMap<u64, u64> = pairs(answer, "latencies").collect();

        for id in asked {
            self.latencies.insert(id, answered.get(&id).copied());
        }

        if epoch_changed {
            return false;
        }

        self.catch_up_with_chat()
    }

    fn catch_up_with_chat(&mut self) -> bool {
        let shown: Vec<(u64, Option<u64>)> = self
            .drawn
            .keys()
            .filter_map(|message| {
                let current = self.latencies.get(message).copied()?;

                Some((*message, current))
            })
            .collect();

        let mut outdated = false;

        for (message, latency) in shown {
            if let Some(drawn) = self.drawn.get_mut(&message)
                && *drawn != latency
            {
                *drawn = latency;
                outdated = true;
            }
        }

        outdated
    }

    fn clear_if_present() {
        let mut guard = KNOWN.lock();

        if guard.is_some() {
            *guard = None;
        }
    }
}

fn pairs<'a>(answer: &'a Value, key: &str) -> impl Iterator<Item = (u64, u64)> + 'a {
    answer
        .get(key)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|pair| Some((pair.get(0)?.as_u64()?, pair.get(1)?.as_u64()?)))
}

pub fn question_text(asked: &[u64]) -> String {
    let mut question = message_latency::LATENCY.to_owned();

    for id in asked {
        question.push(' ');
        question.push_str(&id.to_string());
    }

    question
}

pub fn format_latency(millis: u64) -> String {
    let tenths = millis.saturating_add(50) / 100;

    if tenths < TENTHS_PER_MINUTE {
        return format!(
            "{}.{} s",
            tenths / TENTHS_PER_SECOND,
            tenths % TENTHS_PER_SECOND
        );
    }

    let total_seconds = millis.saturating_add(500) / 1000;
    let minutes = total_seconds / SECONDS_PER_MINUTE;
    let seconds = total_seconds % SECONDS_PER_MINUTE;

    if seconds == 0 {
        format!("{minutes} min")
    } else {
        format!("{minutes} min {seconds} s")
    }
}

impl Source for MessageLatencies {
    fn name(&self) -> &'static str {
        "message latencies"
    }

    fn due(&self, now: Instant) -> Option<Due> {
        if !plugin_switches::was_last_on(message_latency::ID) {
            return None;
        }

        KNOWN.lock().as_ref()?.due(main_thread::available(), now)
    }

    fn question(&self, now: Instant) -> Option<Request> {
        if !plugin_switches::is_on(message_latency::ID) {
            return None;
        }

        let mut known = KNOWN.lock();

        let known = known.get_or_insert_with(Known::default);

        known.schedule.begin(now);
        known.asked = known.take_question();

        Some(Request::Query {
            plugin: message_latency::ID.to_owned(),
            question: question_text(&known.asked),
        })
    }

    fn answered(&self, now: Instant, response: Response) -> Answer {
        let Response::Answer { answer } = response else {
            return Answer::NotUnderstood;
        };

        let outdated = KNOWN
            .lock()
            .get_or_insert_with(Known::default)
            .learn(&answer, now);

        if outdated {
            Answer::Changed
        } else {
            Answer::Unchanged
        }
    }

    fn failed(&self, now: Instant) -> bool {
        let mut known = KNOWN.lock();

        let known = known.get_or_insert_with(Known::default);
        let asked = std::mem::take(&mut known.asked);

        known.pending.extend(asked);

        known.schedule.failed(now)
    }
}

pub fn latency_of(message: u64) -> Option<u64> {
    if !plugin_switches::is_on(message_latency::ID) {
        Known::clear_if_present();

        return None;
    }

    settle_owed_redraw();

    let (latency, is_news) = {
        let mut known = KNOWN.lock();

        let known = known.get_or_insert_with(Known::default);

        let asks_more = known.want_message(message);
        let drawn = known.drew(message);
        let newly_wanted = known.schedule.want();

        (drawn, asks_more || newly_wanted)
    };

    if is_news {
        nudge(&MESSAGE_LATENCIES);
    }

    latency
}

pub fn remember_muted_colour(colour: Option<u32>) {
    if let Some(colour) = colour {
        MUTED_COLOUR.store(colour, Ordering::Relaxed);
    }
}

pub fn muted_colour() -> u32 {
    match MUTED_COLOUR.load(Ordering::Relaxed) {
        0 => FIXED_MUTED_COLOUR,
        colour => colour,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn answered(known: &mut Known, answer: Value, now: Instant) -> bool {
        known.schedule.begin(now);
        known.asked = known.take_question();

        known.learn(&answer, now)
    }

    #[test]
    fn formats_seconds_under_a_minute_and_minutes_from_there() {
        assert_eq!(format_latency(100), "0.1 s");
        assert_eq!(format_latency(2_000), "2.0 s");
        assert_eq!(format_latency(2_400), "2.4 s");
        assert_eq!(format_latency(2_450), "2.5 s");
        assert_eq!(format_latency(59_949), "59.9 s");
        assert_eq!(format_latency(59_950), "1 min");
        assert_eq!(format_latency(60_000), "1 min");
        assert_eq!(format_latency(65_000), "1 min 5 s");
        assert_eq!(format_latency(125_400), "2 min 5 s");
    }

    #[test]
    fn builds_batched_latency_questions() {
        assert_eq!(question_text(&[]), "latency");
        assert_eq!(question_text(&[500, 501]), "latency 500 501");
    }

    #[test]
    fn redraws_only_when_a_drawn_message_changes() {
        let now = Instant::now();
        let mut known = Known::default();

        assert!(known.want_message(500));
        assert!(!known.want_message(500));
        assert_eq!(known.drew(500), None);
        assert!(answered(
            &mut known,
            json!({ "epoch": 1, "latencies": [[500, 2_400]] }),
            now
        ));
        assert_eq!(known.drew(500), Some(2_400));

        assert!(!answered(
            &mut known,
            json!({ "epoch": 1, "latencies": [] }),
            now + WATCH_PACE.fresh_for
        ));

        assert!(answered(
            &mut known,
            Value::Null,
            now + WATCH_PACE.fresh_for * 2
        ));
        assert_eq!(known.drew(500), None);
    }

    #[test]
    fn an_epoch_change_requeues_drawn_messages_and_redraws_on_change() {
        let now = Instant::now();
        let mut known = Known::default();

        known.want_message(500);
        known.drew(500);

        assert!(answered(
            &mut known,
            json!({ "epoch": 1, "latencies": [[500, 2_400]] }),
            now
        ));

        assert!(!answered(
            &mut known,
            json!({ "epoch": 2, "latencies": [] }),
            now + WATCH_PACE.fresh_for
        ));
        assert_eq!(known.pending, vec![500]);

        assert!(answered(
            &mut known,
            json!({ "epoch": 2, "latencies": [] }),
            now + WATCH_PACE.fresh_for + PENDING_PACE.fresh_for
        ));
        assert_eq!(known.drew(500), None);
    }
}
