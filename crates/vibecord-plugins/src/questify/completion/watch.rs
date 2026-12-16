use http::Method;
use serde_json::json;
use vibecord_plugin_api::{Effect, Fetch, Fetched, Notice, Snowflake, Timestamp};

use super::{
    Entry, Phase, QUEST_COMPLETED_TITLE, RETRY_DELAY_MILLIS, Step, WATCH_REPORT_ATTEMPTS,
    WATCH_TICK_MILLIS, clamp_float, number_value, random_between,
};
use crate::questify::Questify;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ReportKind {
    Initial,
    Threshold,
    Final,
}

#[derive(Clone, Debug)]
pub(super) struct WatchReport {
    pub(super) kind: ReportKind,
    pub(super) progress: f64,
    pub(super) attempts_left: u32,
    pub(super) retry_at: Option<Timestamp>,
    pub(super) next_threshold_after: Option<f64>,
}

#[derive(Clone, Debug)]
pub(super) enum WatchAction {
    Tick,
    Report(WatchReport),
}

#[derive(Clone, Debug)]
pub(super) struct Watch {
    pub(super) report_target: f64,
    pub(super) completion_target: f64,
    pub(super) displayed: f64,
    pub(super) reported: f64,
    pub(super) maximum_playback: f64,
    pub(super) next_threshold: f64,
    pub(super) has_reported_initial: bool,
    pub(super) last_tick: Timestamp,
    pub(super) speed_factor: f64,
    pub(super) action: WatchAction,
}

pub(super) fn drive_watch(
    id: Snowflake,
    waiting: &mut bool,
    progress: &mut Option<f64>,
    watch: &mut Watch,
    now: Timestamp,
) -> Step {
    if *waiting {
        return Step::Idle;
    }

    loop {
        match &mut watch.action {
            WatchAction::Tick => {
                let next_tick =
                    Timestamp::from_unix_millis(watch.last_tick.unix_millis + WATCH_TICK_MILLIS);

                if now < next_tick {
                    return Step::Wake(next_tick);
                }

                let elapsed = (now.unix_millis - watch.last_tick.unix_millis) as f64 / 1000.0;

                watch.last_tick = now;
                watch.displayed =
                    clamp_float((watch.displayed + elapsed).min(watch.completion_target));
                watch.reported = clamp_float(
                    (watch.reported + elapsed * watch.speed_factor).min(watch.report_target),
                );
                watch.maximum_playback = watch.maximum_playback.max(watch.reported.floor());
                *progress = Some(watch.displayed);

                if watch.displayed >= watch.completion_target {
                    watch.action = WatchAction::Report(WatchReport {
                        kind: ReportKind::Final,
                        progress: clamp_float(watch.report_target.min(watch.maximum_playback)),
                        attempts_left: WATCH_REPORT_ATTEMPTS,
                        retry_at: None,
                        next_threshold_after: None,
                    });

                    continue;
                }

                if watch.has_reported_initial
                    && watch.reported >= watch.next_threshold
                    && watch.displayed < watch.completion_target
                {
                    let extra = (watch.reported - watch.next_threshold).max(0.0);
                    let report = clamp_float(
                        watch
                            .report_target
                            .min(watch.next_threshold + random_between(0.0, extra)),
                    );
                    let next = clamp_float(report + random_between(6.0, 8.0));

                    watch.action = WatchAction::Report(WatchReport {
                        kind: ReportKind::Threshold,
                        progress: report,
                        attempts_left: 1,
                        retry_at: None,
                        next_threshold_after: Some(next),
                    });

                    continue;
                }

                return Step::Wake(Timestamp::from_unix_millis(
                    now.unix_millis + WATCH_TICK_MILLIS,
                ));
            }

            WatchAction::Report(report) => {
                if let Some(at) = report.retry_at {
                    if now < at {
                        return Step::Wake(at);
                    }

                    report.retry_at = None;
                }

                let fetch = Fetch::discord(Method::POST, format!("/quests/{id}/video-progress"))
                    .json(json!({
                        "timestamp": number_value(report.progress),
                        "stack_trace": "",
                    }))
                    .tagged(format!("video:{id}"));

                *waiting = true;

                return Step::Send(Box::new(fetch));
            }
        }
    }
}

impl Questify {
    pub(super) fn watch_on_fetch(&mut self, id: Snowflake, fetched: &Fetched, now: Timestamp) {
        let response = fetched.response();
        let success = response.is_some_and(|response| response.is_success());
        let body = response
            .filter(|response| response.is_success())
            .and_then(|response| response.json());

        if let Some(body) = &body
            && let Some(name) = self.completion.absorb_body(id, body, now)
        {
            self.effects.push(Effect::Notify(Notice::new(
                QUEST_COMPLETED_TITLE,
                format!("The {name} Quest has completed."),
            )));
        }

        let mut finish = None;
        let Some(entry) = self.completion.entries.get_mut(&id) else {
            return;
        };

        entry.waiting = false;

        let Entry {
            progress, phase, ..
        } = entry;
        let Phase::Watch(watch) = phase else {
            return;
        };

        if success {
            let report = match &watch.action {
                WatchAction::Report(report) => {
                    (report.kind, report.progress, report.next_threshold_after)
                }

                WatchAction::Tick => return,
            };

            match report.0 {
                ReportKind::Final => {
                    finish = Some(true);
                    *progress = Some(watch.completion_target);
                }

                ReportKind::Initial => {
                    watch.has_reported_initial = true;
                    watch.next_threshold = clamp_float(report.1 + random_between(6.0, 8.0));
                    watch.action = WatchAction::Tick;
                    watch.last_tick = now;
                }

                ReportKind::Threshold => {
                    watch.next_threshold = report
                        .2
                        .unwrap_or_else(|| clamp_float(report.1 + random_between(6.0, 8.0)));
                    watch.action = WatchAction::Tick;
                    watch.last_tick = now;
                }
            }
        } else {
            let mut failed = false;

            if let WatchAction::Report(report) = &mut watch.action {
                if report.attempts_left > 1 {
                    report.attempts_left -= 1;
                    report.retry_at = Some(Timestamp::from_unix_millis(
                        now.unix_millis + RETRY_DELAY_MILLIS,
                    ));
                } else {
                    failed = true;
                }
            } else {
                failed = true;
            }

            if failed {
                finish = Some(false);
            }
        }

        if let Some(success) = finish {
            self.finish_entry(id, success, now);
        }
    }
}
