use std::{collections::HashMap, hash::Hash};

use serde_json::Value;
use vibecord_plugin_api::{
    Dispatch, Effect, Fetch, FetchResponse, Fetched, MAX_FETCHES_PER_ROUND, Snowflake, Timestamp,
};

use crate::bounded::Bounded;

const TOO_MANY_REQUESTS: u16 = 429;
const FIRST_SERVER_ERROR: u16 = 500;
const IN_FLIGHT_MILLIS: i64 = 60_000;
const DEFAULT_RETRY_MILLIS: i64 = 5_000;
const SHORTEST_RETRY_MILLIS: i64 = 250;
const LONGEST_RETRY_MILLIS: i64 = 60_000;
const UPDATE_EVENT: &str = "MESSAGE_UPDATE";

pub fn queue(effects: &mut Vec<Effect>, fetches: Vec<Fetch>) {
    for chunk in fetches.chunks(MAX_FETCHES_PER_ROUND) {
        effects.push(Effect::Fetch(chunk.to_vec()));
    }
}

pub fn retry_later(fetched: &Fetched) -> bool {
    match fetched.response() {
        Some(response) => {
            response.status == TOO_MANY_REQUESTS || response.status >= FIRST_SERVER_ERROR
        }

        None => true,
    }
}

pub fn retry_delay(fetched: &Fetched) -> i64 {
    fetched
        .response()
        .and_then(FetchResponse::json)
        .and_then(|body| body.get("retry_after").and_then(Value::as_f64))
        .map(|seconds| (seconds * 1000.0).ceil() as i64)
        .unwrap_or(DEFAULT_RETRY_MILLIS)
        .clamp(SHORTEST_RETRY_MILLIS, LONGEST_RETRY_MILLIS)
}

const TICK_MILLIS: i64 = 60_000;

#[derive(Default)]
pub struct Ticker {
    due: Option<Timestamp>,
    seen: Option<Timestamp>,
}

impl Ticker {
    pub fn start(&mut self, now: Timestamp, effects: &mut Vec<Effect>) {
        self.seen = Some(now);

        if self
            .due
            .is_some_and(|due| now.unix_millis - due.unix_millis <= TICK_MILLIS)
        {
            return;
        }

        self.due = Some(Timestamp::from_unix_millis(now.unix_millis + TICK_MILLIS));
        effects.push(Effect::Timer {
            after_millis: TICK_MILLIS.unsigned_abs(),
        });
    }

    pub fn resume(&mut self, effects: &mut Vec<Effect>) {
        if let Some(seen) = self.seen {
            self.start(seen, effects);
        }
    }

    pub fn fired(&mut self, now: Timestamp) -> bool {
        let fired = self.due.is_some_and(|due| now >= due);

        if fired {
            self.due = None;
        }

        fired
    }
}

pub fn in_flight(since: Timestamp, now: Timestamp) -> bool {
    (now.unix_millis - since.unix_millis).abs() < IN_FLIGHT_MILLIS
}

#[derive(Clone, Debug, PartialEq)]
pub enum Settled {
    Retry,
    Found(Value),
    Refused,
}

struct Asked<A> {
    since: Timestamp,
    about: A,
}

pub struct Lookups<K, V, A = ()> {
    requested: HashMap<K, Asked<A>>,
    results: Bounded<K, V>,
}

impl<K: Clone + Eq + Hash, V> Lookups<K, V> {
    pub fn ask(&mut self, key: K, now: Timestamp, budget: &mut usize) -> bool {
        self.ask_about(key, (), now, budget)
    }
}

impl<K: Clone + Eq + Hash, V, A> Lookups<K, V, A> {
    pub fn new(remembered: usize) -> Self {
        Self {
            requested: HashMap::new(),
            results: Bounded::new(remembered),
        }
    }

    pub fn ask_about(&mut self, key: K, about: A, now: Timestamp, budget: &mut usize) -> bool {
        self.requested
            .retain(|_, asked| in_flight(asked.since, now));

        if *budget == 0 || self.results.contains(&key) || self.requested.contains_key(&key) {
            return false;
        }

        *budget -= 1;
        self.requested.insert(key, Asked { since: now, about });

        true
    }

    pub fn asked(&self, key: &K) -> Option<&A> {
        self.requested.get(key).map(|asked| &asked.about)
    }

    pub fn settle(&mut self, key: &K, fetched: &Fetched) -> Settled {
        self.requested.remove(key);

        if retry_later(fetched) {
            return Settled::Retry;
        }

        fetched
            .success_json()
            .map_or(Settled::Refused, Settled::Found)
    }

    pub fn remember(&mut self, key: K, result: V) {
        self.results.insert(key, result);
    }

    pub fn known(&self, key: &K) -> Option<&V> {
        self.results.get(key)
    }

    pub fn is_known(&self, key: &K) -> bool {
        self.results.contains(key)
    }

    pub fn clear(&mut self) {
        self.requested.clear();
        self.results.clear();
    }
}

pub struct Seen<T> {
    pub message: Value,
    pub about: T,
}

pub enum Redraw {
    Leave,
    Keep(Value),
    Finish(Option<Value>),
}

pub struct Waiting<T = ()> {
    messages: Bounded<Snowflake, Seen<T>>,
}

fn update(message: Value) -> Dispatch {
    Dispatch::new(UPDATE_EVENT, None, message)
}

impl<T> Waiting<T> {
    pub fn new(remembered: usize) -> Self {
        Self {
            messages: Bounded::new(remembered),
        }
    }

    pub fn insert(&mut self, id: Snowflake, message: Value, about: T) {
        self.messages.insert(id, Seen { message, about });
    }

    pub fn get(&self, id: Snowflake) -> Option<&Seen<T>> {
        self.messages.get(&id)
    }

    pub fn get_mut(&mut self, id: Snowflake) -> Option<&mut Seen<T>> {
        self.messages.get_mut(&id)
    }

    pub fn remove(&mut self, id: Snowflake) {
        self.messages.remove(&id);
    }

    pub fn clear(&mut self) {
        self.messages.clear();
    }

    pub fn updates(&self, mut redrawn: impl FnMut(&Seen<T>) -> Option<Value>) -> Vec<Dispatch> {
        self.messages
            .values()
            .filter_map(|seen| redrawn(seen).map(update))
            .collect()
    }

    pub fn advance(&mut self, mut redraw: impl FnMut(&Seen<T>) -> Redraw) -> Vec<Dispatch> {
        let ids: Vec<Snowflake> = self.messages.keys().copied().collect();
        let mut updates = Vec::new();

        for id in ids {
            let Some(seen) = self.messages.get_mut(&id) else {
                continue;
            };

            match redraw(seen) {
                Redraw::Leave => {}

                Redraw::Keep(message) => {
                    seen.message = message.clone();
                    updates.push(update(message));
                }

                Redraw::Finish(message) => {
                    self.messages.remove(&id);
                    updates.extend(message.map(update));
                }
            }
        }

        updates
    }
}

#[cfg(test)]
mod tests {
    use http::Method;
    use serde_json::json;
    use vibecord_plugin_api::{FetchError, FetchResponse};

    use super::*;
    use crate::testing::NOW;

    fn answered(status: u16, body: &str) -> Fetched {
        Fetched {
            fetch: Fetch::discord(Method::GET, "/x"),
            result: Ok(FetchResponse {
                status,
                content_type: None,
                body: body.as_bytes().to_vec(),
            }),
        }
    }

    fn after(millis: i64) -> Timestamp {
        Timestamp::from_unix_millis(NOW.unix_millis + millis)
    }

    #[test]
    fn a_key_is_asked_once_until_its_request_goes_stale() {
        let mut lookups: Lookups<u8, ()> = Lookups::new(4);
        let mut budget = 3;

        assert!(lookups.ask(1, NOW, &mut budget));
        assert!(!lookups.ask(1, after(IN_FLIGHT_MILLIS - 1), &mut budget));
        assert!(lookups.ask(1, after(IN_FLIGHT_MILLIS), &mut budget));
        assert_eq!(budget, 1);
    }

    #[test]
    fn nothing_is_asked_without_budget_or_once_a_result_is_known() {
        let mut lookups: Lookups<u8, &str, &str> = Lookups::new(1);
        let mut budget = 0;

        assert!(!lookups.ask_about(1, "one", NOW, &mut budget));
        assert_eq!(lookups.asked(&1), None);

        budget = 5;
        lookups.remember(1, "found");

        assert!(!lookups.ask_about(1, "one", NOW, &mut budget));
        assert!(lookups.ask_about(2, "two", NOW, &mut budget));
        assert_eq!(lookups.asked(&2), Some(&"two"));
        assert_eq!(budget, 4);

        lookups.remember(3, "newer");

        assert_eq!(lookups.known(&1), None);
        assert!(lookups.is_known(&3));

        lookups.clear();

        assert_eq!(lookups.asked(&2), None);
        assert!(!lookups.is_known(&3));
    }

    #[test]
    fn answers_settle_as_retried_found_or_refused() {
        let mut lookups: Lookups<u8, ()> = Lookups::new(4);
        let offline = Fetched {
            fetch: Fetch::discord(Method::GET, "/x"),
            result: Err(FetchError::NoDiscordSession),
        };
        let mut budget = 1;

        lookups.ask(1, NOW, &mut budget);

        assert_eq!(lookups.settle(&1, &answered(429, "{}")), Settled::Retry);
        assert_eq!(lookups.asked(&1), None);
        assert_eq!(lookups.settle(&1, &answered(503, "{}")), Settled::Retry);
        assert_eq!(lookups.settle(&1, &offline), Settled::Retry);
        assert_eq!(
            lookups.settle(&1, &answered(200, "[1]")),
            Settled::Found(json!([1]))
        );
        assert_eq!(lookups.settle(&1, &answered(404, "{}")), Settled::Refused);
        assert_eq!(lookups.settle(&1, &answered(200, "nope")), Settled::Refused);
    }

    fn waiting() -> Waiting<u8> {
        let mut waiting = Waiting::new(3);

        for id in 1..=3 {
            waiting.insert(Snowflake(u64::from(id)), json!({ "id": id }), id);
        }

        waiting
    }

    #[test]
    fn updates_push_copies_and_keep_what_was_seen() {
        let waiting = waiting();

        let pushed =
            waiting.updates(|seen| (seen.about != 2).then(|| json!({ "redrawn": seen.about })));

        assert_eq!(
            pushed,
            vec![
                update(json!({ "redrawn": 1 })),
                update(json!({ "redrawn": 3 }))
            ]
        );
        assert_eq!(
            waiting.get(Snowflake(1)).map(|seen| &seen.message),
            Some(&json!({ "id": 1 }))
        );
    }

    #[test]
    fn advancing_leaves_keeps_or_forgets_each_message() {
        let mut waiting = waiting();

        let pushed = waiting.advance(|seen| match seen.about {
            1 => Redraw::Leave,
            2 => Redraw::Keep(json!({ "kept": true })),
            _ => Redraw::Finish(Some(json!({ "done": true }))),
        });

        assert_eq!(
            pushed,
            vec![
                update(json!({ "kept": true })),
                update(json!({ "done": true }))
            ]
        );
        assert_eq!(
            waiting.get(Snowflake(2)).map(|seen| &seen.message),
            Some(&json!({ "kept": true }))
        );
        assert!(waiting.get(Snowflake(1)).is_some());
        assert!(waiting.get(Snowflake(3)).is_none());
        assert!(waiting.advance(|_| Redraw::Finish(None)).is_empty());
        assert!(waiting.get(Snowflake(1)).is_none());
    }
}
