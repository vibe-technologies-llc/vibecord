mod feed;
mod line;
mod schedule;
#[cfg(all(test, unix))]
mod tests;

use std::{
    cell::Cell,
    collections::VecDeque,
    panic::{AssertUnwindSafe, catch_unwind},
    path::PathBuf,
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant},
};

use parking_lot::{Condvar, Mutex};
use tracing::warn;
use vibecord_control::{Client, ClientError, Request, Response};

pub use self::{
    feed::Feed,
    schedule::{Due, Pace, Schedule},
};
use self::{line::Line, schedule::Next};
use super::{
    ffi::ScopedCell,
    frames::refresh_main_window_after_frame,
    main_thread::{self, Job},
};

const WORKER_THREAD: &str = "vibecord-control";
const QUESTION_TIMEOUT: Duration = Duration::from_millis(250);
const ACTION_TIMEOUT: Duration = Duration::from_millis(500);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Answer {
    Changed,
    Unchanged,
    NotUnderstood,
}

pub trait Source: Sync {
    fn name(&self) -> &'static str;

    fn due(&self, now: Instant) -> Option<Due>;

    fn question(&self, now: Instant) -> Option<Request>;

    fn answered(&self, now: Instant, response: Response) -> Answer;

    fn failed(&self, now: Instant) -> bool;
}

type Done = Box<dyn FnOnce(Option<Response>) + Send>;

struct Action {
    name: &'static str,
    request: Request,
    done: Done,
}

struct Desk {
    started: bool,
    actions: VecDeque<Action>,
    sources: Vec<&'static dyn Source>,
}

struct Worker {
    socket: Option<PathBuf>,
    redraw: fn(),
    desk: Mutex<Desk>,
    bell: Condvar,
}

enum Work {
    Act(Action),
    Ask(&'static dyn Source),
}

static WORKER: Worker = Worker::new(None, redraw);
static REDRAW_OWED: AtomicBool = AtomicBool::new(false);

thread_local! {
    static HOLDS_THE_DESK: Cell<bool> = const { Cell::new(false) };
}

fn is_same(one: &'static dyn Source, other: &'static dyn Source) -> bool {
    std::ptr::addr_eq(one, other)
}

fn finish(done: Done, name: &str, response: Option<Response>) {
    if catch_unwind(AssertUnwindSafe(|| done(response))).is_err() {
        warn!(action = name, "handling an answer from vibecord panicked");
    }
}

impl Worker {
    const fn new(socket: Option<PathBuf>, redraw: fn()) -> Self {
        Self {
            socket,
            redraw,
            desk: Mutex::new(Desk {
                started: false,
                actions: VecDeque::new(),
                sources: Vec::new(),
            }),
            bell: Condvar::new(),
        }
    }

    fn is_running(&'static self, desk: &mut Desk) -> bool {
        if desk.started {
            return true;
        }

        let spawned = thread::Builder::new()
            .name(WORKER_THREAD.to_owned())
            .spawn(|| self.run());

        match spawned {
            Ok(_) => desk.started = true,
            Err(error) => warn!(%error, "starting the control socket worker failed"),
        }

        desk.started
    }

    fn nudge(&'static self, source: &'static dyn Source) {
        if HOLDS_THE_DESK.get() {
            warn!(
                source = source.name(),
                "a nudge from inside due was ignored"
            );

            return;
        }

        let running = {
            let mut desk = self.desk.lock();

            if !desk.sources.iter().any(|known| is_same(*known, source)) {
                desk.sources.push(source);
            }

            self.is_running(&mut desk)
        };

        if running {
            self.bell.notify_one();
        } else {
            source.failed(Instant::now());
        }
    }

    fn fire(&'static self, action: Action) {
        if HOLDS_THE_DESK.get() {
            warn!(
                action = action.name,
                "an action from inside due was refused"
            );
            finish(action.done, action.name, None);

            return;
        }

        let refused = {
            let mut desk = self.desk.lock();

            if self.is_running(&mut desk) {
                desk.actions.push_back(action);

                None
            } else {
                Some(action)
            }
        };

        match refused {
            Some(action) => finish(action.done, action.name, None),

            None => {
                self.bell.notify_one();
            }
        }
    }

    fn run(&self) {
        let mut line = Line::new(self.socket.clone());

        loop {
            match self.next_work() {
                Work::Act(action) => act(&mut line, action),

                Work::Ask(source) => {
                    if ask(&mut line, source) == Answer::Changed {
                        (self.redraw)();
                    }
                }
            }
        }
    }

    fn next_work(&self) -> Work {
        let mut desk = self.desk.lock();

        loop {
            let now = Instant::now();
            let dues = dues_of(&desk.sources, now);

            match schedule::next(!desk.actions.is_empty(), &dues, now) {
                Next::Act => {
                    if let Some(action) = desk.actions.pop_front() {
                        return Work::Act(action);
                    }
                }

                Next::Ask(source) => return Work::Ask(desk.sources[source]),

                Next::WaitUntil(at) => {
                    self.bell.wait_until(&mut desk, at);
                }

                Next::Sleep => self.bell.wait(&mut desk),
            }
        }
    }
}

fn dues_of(sources: &[&'static dyn Source], now: Instant) -> Vec<Option<Due>> {
    let _holding = ScopedCell::enter(&HOLDS_THE_DESK, true);

    sources
        .iter()
        .map(|source| catch_unwind(AssertUnwindSafe(|| source.due(now))).unwrap_or_default())
        .collect()
}

fn act(line: &mut Line, action: Action) {
    let Action {
        name,
        request,
        done,
    } = action;

    let response = match line.send(&request, ACTION_TIMEOUT) {
        Ok(Response::Refused { refusal }) => {
            warn!(action = name, ?refusal, "vibecord refused an action");
            None
        }

        Ok(response) => Some(response),

        Err(error) => {
            warn!(action = name, %error, "sending an action to vibecord failed");
            None
        }
    };

    finish(done, name, response);
}

fn give_up(source: &dyn Source) -> bool {
    catch_unwind(AssertUnwindSafe(|| source.failed(Instant::now()))).unwrap_or(false)
}

fn ask(line: &mut Line, source: &dyn Source) -> Answer {
    let name = source.name();

    let request = match catch_unwind(AssertUnwindSafe(|| source.question(Instant::now()))) {
        Ok(Some(request)) => request,
        Ok(None) => return Answer::Unchanged,

        Err(_) => {
            give_up(source);
            warn!(source = name, "putting a question to vibecord panicked");

            return Answer::Unchanged;
        }
    };

    let response = match line.send(&request, QUESTION_TIMEOUT) {
        Ok(response) => response,

        Err(error) => {
            if give_up(source) {
                warn!(source = name, %error, "asking vibecord failed, so the last answer stands");
            }

            return Answer::Unchanged;
        }
    };
    let kind = response.name();

    match catch_unwind(AssertUnwindSafe(|| {
        source.answered(Instant::now(), response)
    })) {
        Ok(Answer::NotUnderstood) => {
            if give_up(source) {
                warn!(
                    source = name,
                    answer = kind,
                    "vibecord's answer was not understood, so the last one stands"
                );
            }

            Answer::Unchanged
        }

        Ok(answer) => answer,

        Err(_) => {
            if give_up(source) {
                warn!(
                    source = name,
                    "reading vibecord's answer panicked, so the last one stands"
                );
            }

            Answer::Unchanged
        }
    }
}

pub fn nudge(source: &'static dyn Source) {
    WORKER.nudge(source);
}

pub fn fire(
    name: &'static str,
    request: Request,
    done: impl FnOnce(Option<Response>) + Send + 'static,
) {
    WORKER.fire(Action {
        name,
        request,
        done: Box::new(done),
    });
}

pub fn ask_now<T>(
    timeout: Duration,
    ask: impl FnOnce(&mut Client) -> Result<T, ClientError>,
) -> Result<T, ClientError> {
    ask(&mut Client::from_env(timeout)?)
}

pub fn redraw() {
    if !main_thread::run_on_main_thread(Job::RefreshMainWindow) {
        REDRAW_OWED.store(true, Ordering::Release);
    }
}

pub fn settle_owed_redraw() {
    if REDRAW_OWED.load(Ordering::Relaxed) && REDRAW_OWED.swap(false, Ordering::AcqRel) {
        refresh_main_window_after_frame();
    }
}
