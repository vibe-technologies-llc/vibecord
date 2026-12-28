use std::{
    collections::HashMap,
    time::{Duration, Instant},
};

use parking_lot::Mutex;
use tracing::warn;
use vibecord_control::{MenuEntry, Request, Response};

use super::control_feed::{Answer, Due, Source, ask_now, nudge};

const FRESH_FOR: Duration = Duration::from_secs(1);
const RETRY_AFTER: Duration = Duration::from_secs(1);
const WAIT_AT_MOST: Duration = Duration::from_millis(150);
const REMEMBERED_MESSAGES: usize = 32;

struct Offered {
    entries: Vec<MenuEntry>,
    at: Instant,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Wanted {
    message: u64,
    from: Instant,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Look {
    Fresh,
    StillOpen,
    Opened,
}

#[derive(Default)]
struct Known {
    looked: Option<(u64, Instant)>,
    offered: HashMap<u64, Offered>,
    wanted: Option<Wanted>,
    asking: Option<u64>,
    failed_at: Option<Instant>,
    is_failing: bool,
}

struct MenuEntries;

static KNOWN: Mutex<Option<Known>> = Mutex::new(None);
static MENU_ENTRIES: MenuEntries = MenuEntries;

impl Known {
    fn entries_of(&self, message: u64) -> Vec<MenuEntry> {
        self.offered
            .get(&message)
            .map(|offered| offered.entries.clone())
            .unwrap_or_default()
    }

    fn is_fresh(&self, message: u64, now: Instant) -> bool {
        self.offered
            .get(&message)
            .is_some_and(|offered| now.duration_since(offered.at) < FRESH_FOR)
    }

    fn want(&mut self, message: u64, now: Instant) {
        let is_known = self.wanted.is_some_and(|wanted| wanted.message == message);

        if is_known || self.asking == Some(message) {
            return;
        }

        let from = self
            .failed_at
            .map_or(now, |failed| now.max(failed + RETRY_AFTER));

        self.wanted = Some(Wanted { message, from });
    }

    fn look(&mut self, message: u64, now: Instant) -> Look {
        let was_open = self
            .looked
            .replace((message, now))
            .is_some_and(|(open, at)| open == message && now.duration_since(at) < FRESH_FOR);

        if self.is_fresh(message, now) {
            Look::Fresh
        } else if was_open && self.offered.contains_key(&message) {
            self.want(message, now);

            Look::StillOpen
        } else {
            Look::Opened
        }
    }

    fn learn(&mut self, message: u64, entries: Vec<MenuEntry>, now: Instant) -> bool {
        let changed = self.entries_of(message) != entries;

        if self.offered.len() >= REMEMBERED_MESSAGES {
            self.offered
                .retain(|_, offered| now.duration_since(offered.at) < FRESH_FOR);
        }

        self.offered.insert(message, Offered { entries, at: now });
        self.failed_at = None;
        self.is_failing = false;

        changed
    }

    fn hold_off(&mut self, message: u64, now: Instant) {
        let entries = self.entries_of(message);

        self.offered.insert(message, Offered { entries, at: now });
    }

    fn fail(&mut self, now: Instant) -> bool {
        self.asking = None;
        self.failed_at = Some(now);

        !std::mem::replace(&mut self.is_failing, true)
    }
}

fn offered_in(response: Response) -> Option<Vec<MenuEntry>> {
    match response {
        Response::Entries { entries } => Some(entries),
        _ => None,
    }
}

impl Source for MenuEntries {
    fn name(&self) -> &'static str {
        "menu entries"
    }

    fn due(&self, _now: Instant) -> Option<Due> {
        let wanted = KNOWN.lock().as_ref()?.wanted?;

        Some(Due {
            at: wanted.from,
            hurried: true,
        })
    }

    fn question(&self, _now: Instant) -> Option<Request> {
        let mut known = KNOWN.lock();

        let known = known.as_mut()?;
        let message = known.wanted.take()?.message;

        known.asking = Some(message);

        Some(Request::MenuEntries { message })
    }

    fn answered(&self, now: Instant, response: Response) -> Answer {
        let Some(entries) = offered_in(response) else {
            return Answer::NotUnderstood;
        };

        let mut known = KNOWN.lock();

        let known = known.get_or_insert_with(Known::default);

        let Some(message) = known.asking.take() else {
            return Answer::Unchanged;
        };

        if known.learn(message, entries, now) {
            Answer::Changed
        } else {
            Answer::Unchanged
        }
    }

    fn failed(&self, now: Instant) -> bool {
        let mut known = KNOWN.lock();

        let known = known.get_or_insert_with(Known::default);

        known.wanted = None;

        known.fail(now)
    }
}

fn ask_and_wait(message: u64) {
    let answer = ask_now(WAIT_AT_MOST, |client| client.menu_entries(message));
    let now = Instant::now();

    let mut known = KNOWN.lock();

    let known = known.get_or_insert_with(Known::default);

    match answer {
        Ok(entries) => {
            known.learn(message, entries, now);
        }

        Err(error) => {
            if known.fail(now) {
                warn!(%error, "asking the plugins for menu entries failed");
            }

            known.hold_off(message, now);
        }
    }
}

pub fn entries_for(message: u64) -> Vec<MenuEntry> {
    let look = KNOWN
        .lock()
        .get_or_insert_with(Known::default)
        .look(message, Instant::now());

    match look {
        Look::Fresh => {}
        Look::StillOpen => nudge(&MENU_ENTRIES),
        Look::Opened => ask_and_wait(message),
    }

    KNOWN
        .lock()
        .as_ref()
        .map(|known| known.entries_of(message))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    const MESSAGE: u64 = 9;

    fn entry(command: &str) -> MenuEntry {
        MenuEntry {
            plugin: "message-logger".to_owned(),
            command: command.to_owned(),
            icon: None,
        }
    }

    #[test]
    fn a_menu_waits_when_it_opens_and_never_while_it_stays_open() {
        let start = Instant::now();
        let mut known = Known::default();

        assert_eq!(known.look(MESSAGE, start), Look::Opened);

        known.learn(MESSAGE, vec![entry("Edit History")], start);

        let still = start + FRESH_FOR / 2;
        let old = start + FRESH_FOR;

        assert_eq!(known.look(MESSAGE, still), Look::Fresh);
        assert_eq!(known.look(MESSAGE, old), Look::StillOpen);
        assert_eq!(
            known.wanted,
            Some(Wanted {
                message: MESSAGE,
                from: old,
            })
        );
        assert_eq!(known.entries_of(MESSAGE), [entry("Edit History")]);

        assert_eq!(known.look(MESSAGE + 1, old), Look::Opened);
        assert_eq!(known.look(MESSAGE, old), Look::Opened);
        assert_eq!(known.look(MESSAGE, old + FRESH_FOR), Look::Opened);
    }

    #[test]
    fn a_message_being_asked_about_is_not_asked_about_twice() {
        let mut known = Known {
            asking: Some(MESSAGE),
            ..Known::default()
        };

        known.want(MESSAGE, Instant::now());

        assert_eq!(known.wanted, None);
    }

    #[test]
    fn only_new_entries_change_the_menu() {
        let now = Instant::now();
        let mut known = Known::default();

        assert!(!known.learn(MESSAGE, Vec::new(), now));
        assert!(known.learn(MESSAGE, vec![entry("Translate")], now));
        assert!(!known.learn(MESSAGE, vec![entry("Translate")], now));
        assert!(known.learn(MESSAGE, Vec::new(), now));
    }

    #[test]
    fn a_failure_is_told_once_and_waits_before_the_next_question() {
        let now = Instant::now();
        let mut known = Known::default();

        assert!(known.fail(now));
        assert!(!known.fail(now));

        known.want(MESSAGE, now);

        assert_eq!(
            known.wanted,
            Some(Wanted {
                message: MESSAGE,
                from: now + RETRY_AFTER,
            })
        );
    }
}
