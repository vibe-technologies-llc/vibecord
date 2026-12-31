use std::time::{Duration, Instant};

const RETRIES_WITHOUT_A_READER: u32 = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pace {
    pub fresh_for: Duration,
    pub retry_after: Duration,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Due {
    pub at: Instant,
    pub hurried: bool,
}

impl Due {
    pub fn calmly(at: Instant) -> Self {
        Self { at, hurried: false }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Next {
    Act,
    Ask(usize),
    WaitUntil(Instant),
    Sleep,
}

pub fn next(actions_waiting: bool, dues: &[Option<Due>], now: Instant) -> Next {
    if actions_waiting {
        return Next::Act;
    }

    let waiting = || {
        dues.iter()
            .enumerate()
            .filter_map(|(source, due)| Some((source, (*due)?)))
    };

    let ready = waiting()
        .filter(|(_, due)| due.at <= now)
        .min_by_key(|(_, due)| (!due.hurried, due.at));

    if let Some((source, _)) = ready {
        return Next::Ask(source);
    }

    waiting()
        .map(|(_, due)| due.at)
        .min()
        .map_or(Next::Sleep, Next::WaitUntil)
}

#[derive(Debug)]
pub struct Schedule {
    wanted: bool,
    again_at: Option<Instant>,
    begun: Option<Instant>,
    finished: Option<Instant>,
    answered_from: Option<Instant>,
    failures: u32,
}

impl Default for Schedule {
    fn default() -> Self {
        Self::new()
    }
}

impl Schedule {
    pub const fn new() -> Self {
        Self {
            wanted: false,
            again_at: None,
            begun: None,
            finished: None,
            answered_from: None,
            failures: 0,
        }
    }

    pub fn want(&mut self) -> bool {
        !std::mem::replace(&mut self.wanted, true)
    }

    pub fn expire(&mut self) {
        self.wanted = true;
        self.finished = None;
    }

    pub fn ask_again_at(&mut self, at: Option<Instant>) {
        self.again_at = at;
    }

    pub fn is_failing(&self) -> bool {
        self.failures > 0
    }

    pub fn is_asking(&self) -> bool {
        self.begun.is_some()
    }

    #[cfg(all(test, unix))]
    pub fn is_wanted(&self) -> bool {
        self.wanted
    }

    pub fn is_unanswered(&self) -> bool {
        self.answered_from.is_none()
    }

    pub fn answers_from(&self, moment: Instant) -> bool {
        self.answered_from.is_some_and(|from| from >= moment)
    }

    pub fn rests_until(&self, pace: Pace) -> Option<Instant> {
        let pause = if self.is_failing() {
            pace.retry_after
        } else {
            pace.fresh_for
        };

        self.finished.map(|finished| finished + pause)
    }

    pub fn is_stale(&self, pace: Pace, now: Instant) -> bool {
        self.rests_until(pace).is_none_or(|until| until <= now)
    }

    pub fn is_fetching(&self, pace: Pace, now: Instant) -> bool {
        self.is_asking() || self.due_at(pace, now).is_some_and(|at| at <= now)
    }

    pub fn due_at(&self, pace: Pace, now: Instant) -> Option<Instant> {
        if self.is_asking() {
            return None;
        }

        let wanted_at = self.wanted.then(|| self.rests_until(pace).unwrap_or(now));

        wanted_at.into_iter().chain(self.again_at).min()
    }

    pub fn begin(&mut self, now: Instant) {
        self.wanted = false;
        self.again_at = None;
        self.begun = Some(now);
    }

    pub fn answered(&mut self, now: Instant) {
        self.finish(now);
        self.failures = 0;
    }

    pub fn failed(&mut self, now: Instant) -> bool {
        self.finish(now);
        self.failures += 1;
        self.wanted |= self.failures <= RETRIES_WITHOUT_A_READER;

        self.failures == 1
    }

    fn finish(&mut self, now: Instant) {
        self.answered_from = Some(self.begun.take().unwrap_or(now));
        self.finished = Some(now);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PACE: Pace = Pace {
        fresh_for: Duration::from_secs(2),
        retry_after: Duration::from_secs(5),
    };
    const SECOND: Duration = Duration::from_secs(1);

    #[test]
    fn many_readers_make_one_question() {
        let start = Instant::now();
        let mut schedule = Schedule::new();

        assert!(schedule.want());
        assert!(!schedule.want());
        assert!(!schedule.want());
        assert_eq!(schedule.due_at(PACE, start), Some(start));

        schedule.begin(start);

        assert_eq!(schedule.due_at(PACE, start), None);

        schedule.answered(start);

        assert_eq!(schedule.due_at(PACE, start + 10 * SECOND), None);
    }

    #[test]
    fn an_answer_is_asked_for_again_only_once_it_is_old() {
        let start = Instant::now();
        let mut schedule = Schedule::new();

        schedule.want();
        schedule.begin(start);
        schedule.answered(start);
        schedule.want();

        assert!(!schedule.is_stale(PACE, start + SECOND));
        assert!(!schedule.is_fetching(PACE, start + SECOND));
        assert_eq!(
            schedule.due_at(PACE, start + SECOND),
            Some(start + 2 * SECOND)
        );
        assert!(schedule.is_stale(PACE, start + 2 * SECOND));
        assert!(schedule.is_fetching(PACE, start + 2 * SECOND));
    }

    #[test]
    fn a_reader_during_a_question_is_heard_after_it() {
        let start = Instant::now();
        let mut schedule = Schedule::new();

        schedule.want();
        schedule.begin(start);

        assert!(schedule.want());
        assert!(schedule.is_fetching(PACE, start));

        schedule.answered(start + SECOND);

        assert_eq!(schedule.due_at(PACE, start), Some(start + 3 * SECOND));
    }

    #[test]
    fn failures_back_off_are_told_once_and_stop_without_a_reader() {
        let start = Instant::now();
        let mut schedule = Schedule::new();

        schedule.want();
        schedule.begin(start);

        assert!(schedule.failed(start));
        assert_eq!(schedule.due_at(PACE, start), Some(start + 5 * SECOND));

        for _ in 0..RETRIES_WITHOUT_A_READER {
            schedule.begin(start);

            assert!(!schedule.failed(start));
        }

        assert_eq!(schedule.due_at(PACE, start), None);

        schedule.want();

        assert_eq!(schedule.due_at(PACE, start), Some(start + 5 * SECOND));

        schedule.begin(start);
        schedule.answered(start);
        schedule.begin(start);

        assert!(schedule.failed(start));
    }

    #[test]
    fn an_expired_answer_is_asked_for_at_once() {
        let start = Instant::now();
        let mut schedule = Schedule::new();

        schedule.begin(start);
        schedule.answered(start);
        schedule.expire();

        assert_eq!(schedule.due_at(PACE, start), Some(start));
    }

    #[test]
    fn a_question_can_come_back_without_a_reader() {
        let start = Instant::now();
        let mut schedule = Schedule::new();

        schedule.begin(start);
        schedule.answered(start);
        schedule.ask_again_at(Some(start + SECOND));

        assert_eq!(schedule.due_at(PACE, start), Some(start + SECOND));

        schedule.begin(start + SECOND);
        schedule.answered(start + SECOND);

        assert_eq!(schedule.due_at(PACE, start), None);
    }

    #[test]
    fn an_answer_counts_from_when_its_question_was_asked() {
        let start = Instant::now();
        let mut schedule = Schedule::new();

        schedule.begin(start);
        schedule.answered(start + 2 * SECOND);

        assert!(schedule.answers_from(start));
        assert!(!schedule.answers_from(start + SECOND));
    }

    #[test]
    fn actions_go_first_then_hurried_questions_then_the_oldest() {
        let start = Instant::now();
        let calm = |after: u32| Some(Due::calmly(start + after * SECOND));
        let hurried = |after: u32| {
            Some(Due {
                at: start + after * SECOND,
                hurried: true,
            })
        };
        let now = start + 5 * SECOND;

        assert_eq!(next(true, &[calm(0), hurried(0)], now), Next::Act);
        assert_eq!(next(false, &[calm(0), hurried(4)], now), Next::Ask(1));
        assert_eq!(next(false, &[None, calm(3), calm(2)], now), Next::Ask(2));
        assert_eq!(
            next(false, &[hurried(9), calm(7)], now),
            Next::WaitUntil(start + 7 * SECOND)
        );
        assert_eq!(next(false, &[None, None], now), Next::Sleep);
    }
}
