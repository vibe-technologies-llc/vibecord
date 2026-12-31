use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use parking_lot::Mutex;
use tracing::warn;
use vibecord_control::{Request, Response};

use super::{
    Answer, Source, ask_now, nudge, redraw,
    schedule::{Due, Pace, Schedule},
};

struct State<T> {
    latest: Option<Arc<T>>,
    schedule: Schedule,
    edits: u64,
    asked_at_edit: u64,
}

pub struct Feed<T: 'static> {
    name: &'static str,
    pace: Pace,
    request: fn() -> Request,
    parse: fn(Response) -> Option<T>,
    comes_back: fn(&T, Instant) -> Option<Duration>,
    state: Mutex<State<T>>,
}

fn never<T>(_: &T, _: Instant) -> Option<Duration> {
    None
}

impl<T: Clone + PartialEq + Send + Sync + 'static> Feed<T> {
    pub const fn new(
        name: &'static str,
        pace: Pace,
        request: fn() -> Request,
        parse: fn(Response) -> Option<T>,
    ) -> Self {
        Self {
            name,
            pace,
            request,
            parse,
            comes_back: never::<T>,
            state: Mutex::new(State {
                latest: None,
                schedule: Schedule::new(),
                edits: 0,
                asked_at_edit: 0,
            }),
        }
    }

    pub const fn coming_back(mut self, comes_back: fn(&T, Instant) -> Option<Duration>) -> Self {
        self.comes_back = comes_back;
        self
    }

    pub fn refresh(&'static self) {
        let newly_wanted = self.state.lock().schedule.want();

        if newly_wanted {
            nudge(self);
        }
    }

    pub fn latest(&'static self) -> Option<Arc<T>> {
        self.refresh();

        self.last_known()
    }

    pub fn last_known(&self) -> Option<Arc<T>> {
        self.state.lock().latest.clone()
    }

    pub fn latest_and_fetching(&'static self) -> (Option<Arc<T>>, bool) {
        self.refresh();

        let state = self.state.lock();

        (
            state.latest.clone(),
            state.schedule.is_fetching(self.pace, Instant::now()),
        )
    }

    pub fn latest_or_ask(&'static self, timeout: Duration) -> Option<Arc<T>> {
        if self
            .state
            .lock()
            .schedule
            .is_stale(self.pace, Instant::now())
        {
            match ask_now(timeout, |client| client.send(&(self.request)())) {
                Ok(response) => self.answer_a_click(response),

                Err(error) => {
                    if self.state.lock().schedule.failed(Instant::now()) {
                        warn!(source = self.name, %error, "asking vibecord on a click failed, so the last answer stands");
                    }
                }
            }

            nudge(self);
        }

        self.latest()
    }

    fn answer_a_click(&self, response: Response) {
        let Some(value) = (self.parse)(response) else {
            self.state.lock().schedule.failed(Instant::now());

            return;
        };

        let changed = {
            let mut state = self.state.lock();

            state.schedule.answered(Instant::now());

            self.store(&mut state, value)
        };

        if changed {
            redraw();
        }
    }

    fn store(&self, state: &mut State<T>, value: T) -> bool {
        let now = Instant::now();
        let back = (self.comes_back)(&value, now).map(|after| now + after);
        let changed = state.latest.as_deref() != Some(&value);

        state.schedule.ask_again_at(back);
        state.edits += 1;

        if changed {
            state.latest = Some(Arc::new(value));
        }

        changed
    }

    pub fn set(&'static self, value: T) -> bool {
        let changed = self.store(&mut self.state.lock(), value);

        nudge(self);

        changed
    }

    pub fn edit(&self, change: impl FnOnce(&mut T)) -> bool {
        let mut state = self.state.lock();

        let Some(mut value) = state.latest.as_deref().cloned() else {
            return false;
        };

        change(&mut value);

        self.store(&mut state, value)
    }

    pub fn edit_or_default(&self, change: impl FnOnce(&mut T)) -> bool
    where
        T: Default,
    {
        let mut state = self.state.lock();

        let mut value = state.latest.as_deref().cloned().unwrap_or_default();

        change(&mut value);

        self.store(&mut state, value)
    }

    pub fn expire(&'static self) {
        self.state.lock().schedule.expire();

        nudge(self);
    }
}

impl<T: Clone + PartialEq + Send + Sync + 'static> Source for Feed<T> {
    fn name(&self) -> &'static str {
        self.name
    }

    fn due(&self, now: Instant) -> Option<Due> {
        self.state
            .lock()
            .schedule
            .due_at(self.pace, now)
            .map(Due::calmly)
    }

    fn question(&self, now: Instant) -> Option<Request> {
        let mut state = self.state.lock();

        state.schedule.begin(now);
        state.asked_at_edit = state.edits;

        Some((self.request)())
    }

    fn answered(&self, now: Instant, response: Response) -> Answer {
        let Some(value) = (self.parse)(response) else {
            return Answer::NotUnderstood;
        };

        let mut state = self.state.lock();

        state.schedule.answered(now);

        if state.edits != state.asked_at_edit {
            state.schedule.want();

            return Answer::Unchanged;
        }

        if self.store(&mut state, value) {
            Answer::Changed
        } else {
            Answer::Unchanged
        }
    }

    fn failed(&self, now: Instant) -> bool {
        self.state.lock().schedule.failed(now)
    }
}

#[cfg(all(test, unix))]
impl<T: Clone + PartialEq + Send + Sync + 'static> Feed<T> {
    pub fn wish(&self) {
        self.state.lock().schedule.want();
    }

    pub fn keep(&self, value: T) {
        self.store(&mut self.state.lock(), value);
    }

    pub fn kept(&self) -> Option<T> {
        self.state.lock().latest.as_deref().cloned()
    }

    pub fn is_failing(&self) -> bool {
        self.state.lock().schedule.is_failing()
    }

    pub fn is_asking_or_wanted(&self) -> bool {
        let state = self.state.lock();

        state.schedule.is_asking() || state.schedule.is_wanted()
    }
}
