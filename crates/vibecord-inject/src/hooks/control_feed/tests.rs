use std::{
    io::{BufRead, BufReader, Write},
    os::unix::net::{UnixListener, UnixStream},
    path::Path,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicUsize, Ordering},
        mpsc::{Receiver, Sender, channel},
    },
};

use serde_json::{Value, json};

use super::*;

const PACE: Pace = Pace {
    fresh_for: Duration::from_millis(10),
    retry_after: Duration::from_millis(10),
};
const SLOW: Pace = Pace {
    fresh_for: Duration::from_secs(60),
    retry_after: Duration::from_millis(10),
};
const PATIENCE: Duration = Duration::from_secs(10);

static SOCKETS: AtomicUsize = AtomicUsize::new(0);

struct Server {
    path: PathBuf,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

fn serve_connection(stream: UnixStream, answer: &dyn Fn(usize, &Request) -> Reply, at: usize) {
    let mut writer = stream.try_clone().unwrap();

    for line in BufReader::new(stream).lines() {
        let Ok(line) = line else {
            return;
        };
        let request = serde_json::from_str(&line).unwrap();

        match answer(at, &request) {
            Reply::Say(response) => {
                let mut encoded = serde_json::to_vec(&response).unwrap();

                encoded.push(b'\n');

                if writer.write_all(&encoded).is_err() {
                    return;
                }
            }

            Reply::StaySilent => {}

            Reply::HangUpAfter(response) => {
                let mut encoded = serde_json::to_vec(&response).unwrap();

                encoded.push(b'\n');

                let _ = writer.write_all(&encoded);

                return;
            }
        }
    }
}

enum Reply {
    Say(Response),
    StaySilent,
    HangUpAfter(Response),
}

fn serve(answer: impl Fn(usize, &Request) -> Reply + Send + Sync + 'static) -> Server {
    let path = std::env::temp_dir().join(format!(
        "vibecord-feed-{}-{}.sock",
        std::process::id(),
        SOCKETS.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_file(&path);
    let listener = UnixListener::bind(&path).unwrap();
    let answer = Arc::new(answer);

    thread::spawn(move || {
        for (at, stream) in listener.incoming().enumerate() {
            let answer = answer.clone();

            thread::spawn(move || serve_connection(stream.unwrap(), &*answer, at));
        }
    });

    Server { path }
}

fn worker(path: &Path, redraw: fn()) -> &'static Worker {
    Box::leak(Box::new(Worker::new(Some(path.to_owned()), redraw)))
}

fn say(value: impl Into<Value>) -> Reply {
    Reply::Say(Response::Answer {
        answer: value.into(),
    })
}

fn question(name: &str) -> Request {
    Request::Query {
        plugin: "test".to_owned(),
        question: name.to_owned(),
    }
}

fn asked(request: &Request) -> &str {
    match request {
        Request::Query { question, .. } => question,
        Request::Act { action, .. } => action,
        _ => "",
    }
}

fn number(response: Response) -> Option<u64> {
    match response {
        Response::Answer { answer } => answer.as_u64(),
        _ => None,
    }
}

fn feed(pace: Pace) -> &'static Feed<u64> {
    Box::leak(Box::new(Feed::new(
        "number",
        pace,
        || question("number"),
        number,
    )))
}

fn eventually(what: &str, holds: impl Fn() -> bool) {
    let until = Instant::now() + PATIENCE;

    while !holds() {
        assert!(Instant::now() < until, "{what} never happened");

        thread::sleep(Duration::from_millis(1));
    }
}

fn nothing() {}

fn told(sender: &Sender<String>, name: &str) -> impl FnOnce(Option<Response>) + Send + 'static {
    let sender = sender.clone();
    let name = name.to_owned();

    move |response| {
        let _ = sender.send(format!("{name}:{}", response.is_some()));
    }
}

fn act_named(name: &'static str, done: impl FnOnce(Option<Response>) + Send + 'static) -> Action {
    Action {
        name,
        request: Request::Act {
            plugin: "test".to_owned(),
            action: name.to_owned(),
        },
        done: Box::new(done),
    }
}

fn heard(receiver: &Receiver<String>) -> String {
    receiver.recv_timeout(PATIENCE).unwrap()
}

#[test]
fn only_a_changed_answer_redraws() {
    static REDRAWS: AtomicUsize = AtomicUsize::new(0);

    let answered = Arc::new(AtomicUsize::new(0));
    let counted = answered.clone();

    let server = serve(move |_, _| {
        let before = counted.fetch_add(1, Ordering::SeqCst);

        say(if before < 3 { 1 } else { 2 })
    });

    let worker = worker(&server.path, || {
        REDRAWS.fetch_add(1, Ordering::SeqCst);
    });
    let feed = feed(PACE);

    for already in 0..3 {
        feed.wish();
        worker.nudge(feed);
        eventually("an answer", || {
            answered.load(Ordering::SeqCst) > already && !feed.is_asking_or_wanted()
        });
    }

    assert_eq!(feed.kept(), Some(1));

    eventually("the first redraw", || REDRAWS.load(Ordering::SeqCst) == 1);

    feed.wish();
    worker.nudge(feed);
    eventually("the change", || feed.kept() == Some(2));
    eventually("the second redraw", || REDRAWS.load(Ordering::SeqCst) == 2);
}

#[test]
fn a_failure_keeps_the_last_answer() {
    let server = serve(|_, _| {
        Reply::Say(Response::Refused {
            refusal: vibecord_control::Refusal::PluginOff {
                plugin: "test".to_owned(),
            },
        })
    });

    let worker = worker(&server.path, nothing);
    let feed = feed(PACE);

    feed.keep(7);
    feed.wish();
    worker.nudge(feed);
    eventually("the failure", || feed.is_failing());

    assert_eq!(feed.kept(), Some(7));
}

#[test]
fn an_action_overtakes_the_questions_that_wait() {
    let (order, ordered) = channel();
    let (started, starts) = channel();
    let (release, released) = channel::<()>();
    let released = Mutex::new(released);
    let started = Mutex::new(started);
    let order = Mutex::new(order);

    let server = serve(move |_, request| {
        let name = asked(request).to_owned();

        if name == "held" {
            let _ = started.lock().send(());
            let _ = released.lock().recv();
        }

        let _ = order.lock().send(name);

        say(1)
    });

    let worker = worker(&server.path, nothing);
    let feed = feed(SLOW);
    let (sender, receiver) = channel();

    worker.fire(act_named("held", told(&sender, "held")));
    starts.recv_timeout(PATIENCE).unwrap();
    feed.wish();
    worker.nudge(feed);
    worker.fire(act_named("clicked", told(&sender, "clicked")));
    release.send(()).unwrap();

    assert_eq!(heard(&receiver), "held:true");
    assert_eq!(heard(&receiver), "clicked:true");
    assert_eq!(
        [heard(&ordered), heard(&ordered), heard(&ordered)],
        ["held", "clicked", "number"]
    );
}

#[test]
fn a_line_that_timed_out_is_replaced_so_replies_never_shift() {
    let server = serve(|connection, request| {
        if connection == 0 && asked(request) == "first" {
            Reply::StaySilent
        } else {
            say(json!([connection, asked(request)]))
        }
    });

    let mut line = Line::new(Some(server.path.clone()));

    let first = line.send(&question("first"), Duration::from_millis(20));
    let second = line.send(&question("second"), PATIENCE).unwrap();
    let third = line.send(&question("third"), PATIENCE).unwrap();

    assert!(matches!(first, Err(ClientError::Read(_))));
    assert_eq!(
        second,
        Response::Answer {
            answer: json!([1, "second"]),
        }
    );
    assert_eq!(
        third,
        Response::Answer {
            answer: json!([1, "third"]),
        }
    );
}

#[test]
fn a_line_the_server_closed_is_opened_again_for_the_same_request() {
    let server = serve(|connection, _| {
        if connection == 0 {
            Reply::HangUpAfter(Response::Started)
        } else {
            say(connection)
        }
    });

    let mut line = Line::new(Some(server.path.clone()));

    assert_eq!(
        line.send(&question("first"), PATIENCE).unwrap(),
        Response::Started
    );

    thread::sleep(Duration::from_millis(50));

    assert_eq!(
        line.send(&question("second"), PATIENCE).unwrap(),
        Response::Answer { answer: json!(1) }
    );
}

#[test]
fn a_panicking_parser_stops_neither_the_worker_nor_other_feeds() {
    let server = serve(|_, _| say(5));
    let worker = worker(&server.path, nothing);

    let broken: &'static Feed<u64> = Box::leak(Box::new(Feed::new(
        "broken",
        PACE,
        || question("broken"),
        |_| panic!("this parser is broken on purpose"),
    )));
    let healthy = feed(PACE);

    broken.wish();
    worker.nudge(broken);
    eventually("the broken feed's failure", || broken.is_failing());

    healthy.wish();
    worker.nudge(healthy);
    eventually("the healthy feed's answer", || healthy.kept() == Some(5));

    assert_eq!(broken.kept(), None);
}

#[test]
fn an_action_whose_handler_panics_does_not_stop_the_next() {
    let server = serve(|_, _| say(1));
    let worker = worker(&server.path, nothing);
    let (sender, receiver) = channel();

    worker.fire(act_named("broken", |_| {
        panic!("this handler is broken on purpose")
    }));
    worker.fire(act_named("next", told(&sender, "next")));

    assert_eq!(heard(&receiver), "next:true");
}

#[test]
fn an_unanswered_action_is_told_so() {
    let (sender, receiver) = channel();
    let worker = worker(Path::new("/nonexistent/vibecord.sock"), nothing);

    worker.fire(act_named("lost", told(&sender, "lost")));

    assert_eq!(heard(&receiver), "lost:false");
}

#[test]
fn an_answer_asked_for_before_an_edit_does_not_undo_it() {
    let feed = feed(PACE);
    let now = Instant::now();

    feed.keep(1);
    feed.question(now);

    assert!(feed.edit(|value| *value = 2));
    assert_eq!(
        feed.answered(now, Response::Answer { answer: json!(1) }),
        Answer::Unchanged
    );
    assert_eq!(feed.kept(), Some(2));
    assert_eq!(feed.due(now), Some(Due::calmly(now + PACE.fresh_for)));

    feed.question(now);

    assert_eq!(
        feed.answered(now, Response::Answer { answer: json!(3) }),
        Answer::Changed
    );
    assert_eq!(feed.kept(), Some(3));
}

#[test]
fn a_click_that_got_no_answer_leaves_the_question_to_the_worker() {
    let numbers = feed(SLOW);
    let source: &'static dyn Source = numbers;

    let answer = numbers.latest_or_ask(Duration::from_millis(1));
    let is_known = WORKER
        .desk
        .lock()
        .sources
        .iter()
        .any(|known| is_same(*known, source));

    assert_eq!(answer, None);
    assert!(is_known);
}

struct NudgesFromDue {
    worker: OnceLock<&'static Worker>,
    refused: AtomicUsize,
}

impl Source for NudgesFromDue {
    fn name(&self) -> &'static str {
        "nudges from due"
    }

    fn due(&self, _now: Instant) -> Option<Due> {
        static OTHER: NudgesFromDue = NudgesFromDue::new();

        let worker = self.worker.get()?;

        worker.nudge(&OTHER);
        worker.fire(act_named("from due", |response| {
            assert!(response.is_none());
        }));
        self.refused.fetch_add(1, Ordering::SeqCst);

        None
    }

    fn question(&self, _now: Instant) -> Option<Request> {
        None
    }

    fn answered(&self, _now: Instant, _response: Response) -> Answer {
        Answer::Unchanged
    }

    fn failed(&self, _now: Instant) -> bool {
        false
    }
}

impl NudgesFromDue {
    const fn new() -> Self {
        Self {
            worker: OnceLock::new(),
            refused: AtomicUsize::new(0),
        }
    }
}

#[test]
fn a_due_that_nudges_or_fires_cannot_freeze_the_worker() {
    static SOURCE: NudgesFromDue = NudgesFromDue::new();

    let server = serve(|_, _| say(1));

    let worker = worker(&server.path, nothing);
    let (sender, receiver) = channel();

    let _ = SOURCE.worker.set(worker);

    worker.nudge(&SOURCE);
    eventually("a due that nudged", || {
        SOURCE.refused.load(Ordering::SeqCst) > 0
    });
    worker.fire(act_named("clicked", told(&sender, "clicked")));

    assert_eq!(heard(&receiver), "clicked:true");
}
