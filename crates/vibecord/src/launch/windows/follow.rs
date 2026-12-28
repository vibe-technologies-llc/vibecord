use std::time::{Duration, Instant};

const SUCCESSOR_GRACE: Duration = Duration::from_secs(2);
const HANDOVER_LIMIT: Duration = Duration::from_secs(30);
const DIRECT_SETTLE: Duration = Duration::from_secs(3);
const MOST_REPLACEMENTS: u32 = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Role {
    Client,
    Helper,
    Updater,
    Stranger,
}

impl Role {
    pub(super) fn belongs_to_phoenix(self) -> bool {
        matches!(self, Self::Client | Self::Helper)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Route {
    Proxied,
    Direct,
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Sighting {
    pub(super) pid: u32,
    pub(super) role: Role,
    pub(super) window: bool,
    pub(super) route: Route,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Step {
    Wait,
    Follow(Sighting),
    Replace,
    End,
}

#[derive(Debug, Default)]
pub(super) struct Course {
    without_client: Option<Instant>,
    direct: Option<(u32, Instant)>,
    replacements: u32,
}

impl Course {
    pub(super) fn step(&mut self, now: Instant, seen: &[Sighting]) -> Step {
        let clients: Vec<&Sighting> = seen
            .iter()
            .filter(|sighting| sighting.role == Role::Client)
            .collect();

        if clients.is_empty() {
            return self.step_without_client(now, seen);
        }

        self.without_client = None;

        let Some(front) = clients.iter().find(|client| client.window) else {
            self.direct = None;
            return Step::Wait;
        };

        let bypasses = clients.iter().all(|client| client.route == Route::Direct);

        if !bypasses || self.replacements >= MOST_REPLACEMENTS {
            self.direct = None;
            return Step::Follow(**front);
        }

        let since = match self.direct {
            Some((pid, since)) if pid == front.pid => since,
            _ => now,
        };

        self.direct = Some((front.pid, since));

        if now.duration_since(since) >= DIRECT_SETTLE {
            Step::Replace
        } else {
            Step::Wait
        }
    }

    fn step_without_client(&mut self, now: Instant, seen: &[Sighting]) -> Step {
        self.direct = None;

        let since = *self.without_client.get_or_insert(now);
        let handing_over = seen
            .iter()
            .any(|sighting| matches!(sighting.role, Role::Helper | Role::Updater));
        let patience = if handing_over {
            HANDOVER_LIMIT
        } else {
            SUCCESSOR_GRACE
        };

        if now.duration_since(since) >= patience {
            Step::End
        } else {
            Step::Wait
        }
    }

    pub(super) fn replaced(&mut self) {
        self.without_client = None;
        self.direct = None;
        self.replacements += 1;
    }

    pub(super) fn stop_replacing(&mut self) {
        self.replacements = MOST_REPLACEMENTS;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seen(pid: u32, role: Role, window: bool, route: Route) -> Sighting {
        Sighting {
            pid,
            role,
            window,
            route,
        }
    }

    fn after(start: Instant, seconds: u64) -> Instant {
        start + Duration::from_secs(seconds)
    }

    #[test]
    fn the_run_ends_shortly_after_the_last_client() {
        let start = Instant::now();
        let stranger = [seen(9, Role::Stranger, true, Route::Direct)];

        let mut course = Course::default();

        assert_eq!(course.step(start, &stranger), Step::Wait);
        assert_eq!(course.step(after(start, 1), &[]), Step::Wait);
        assert_eq!(course.step(after(start, 2), &stranger), Step::End);
    }

    #[test]
    fn an_updater_or_helper_is_waited_for_but_not_forever() {
        for role in [Role::Updater, Role::Helper] {
            let start = Instant::now();
            let handover = [seen(5, role, false, Route::Direct)];

            let mut course = Course::default();

            assert_eq!(course.step(start, &handover), Step::Wait);
            assert_eq!(course.step(after(start, 29), &handover), Step::Wait);
            assert_eq!(course.step(after(start, 30), &handover), Step::End);
        }
    }

    #[test]
    fn a_restarted_client_with_the_proxy_is_followed_and_starts_the_wait_over() {
        let start = Instant::now();
        let hidden = [seen(7, Role::Client, false, Route::Proxied)];
        let shown = seen(7, Role::Client, true, Route::Proxied);

        let mut course = Course::default();

        assert_eq!(course.step(start, &[]), Step::Wait);
        assert_eq!(course.step(after(start, 1), &hidden), Step::Wait);
        assert_eq!(course.step(after(start, 60), &[shown]), Step::Follow(shown));
        assert_eq!(course.step(after(start, 61), &[]), Step::Wait);
        assert_eq!(course.step(after(start, 63), &[]), Step::End);
    }

    #[test]
    fn a_client_that_settles_without_the_proxy_is_replaced_a_bounded_number_of_times() {
        let start = Instant::now();

        let mut course = Course::default();

        for round in 0..MOST_REPLACEMENTS {
            let at = after(start, u64::from(round) * 100);
            let direct = [seen(round + 1, Role::Client, true, Route::Direct)];

            assert_eq!(course.step(at, &direct), Step::Wait);
            assert_eq!(course.step(after(at, 2), &direct), Step::Wait);
            assert_eq!(course.step(after(at, 3), &direct), Step::Replace);

            course.replaced();
        }

        let last = seen(50, Role::Client, true, Route::Direct);

        assert_eq!(course.step(after(start, 900), &[last]), Step::Follow(last));
        assert_eq!(course.step(after(start, 999), &[last]), Step::Follow(last));
    }

    #[test]
    fn a_client_is_left_alone_while_hidden_or_when_its_route_is_not_certain() {
        let start = Instant::now();
        let hidden = seen(1, Role::Client, false, Route::Direct);
        let unknown = seen(1, Role::Client, true, Route::Unknown);
        let direct = seen(1, Role::Client, true, Route::Direct);
        let proxied = seen(2, Role::Client, false, Route::Proxied);

        let mut course = Course::default();

        for seconds in [0, 10, 20] {
            let now = after(start, seconds);

            assert_eq!(course.step(now, &[hidden]), Step::Wait);
            assert_eq!(course.step(now, &[unknown]), Step::Follow(unknown));
            assert_eq!(course.step(now, &[direct, proxied]), Step::Follow(direct));
        }

        course.stop_replacing();

        assert_eq!(
            course.step(after(start, 30), &[direct]),
            Step::Follow(direct)
        );
        assert_eq!(
            course.step(after(start, 40), &[direct]),
            Step::Follow(direct)
        );
    }
}
