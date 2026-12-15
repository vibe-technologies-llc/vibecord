use http::Method;
use serde_json::{Map, Value};
use vibecord_plugin_api::{Effect, Fetch, Fetched, Notice, Snowflake, Timestamp};

use super::{
    Entry, HEARTBEAT_ATTEMPTS, MAX_PLAY_HEARTBEAT_MILLIS, PLAY_HEARTBEAT_BUFFER_MILLIS, Phase,
    QUEST_COMPLETED_TITLE, RETRY_DELAY_MILLIS, Step, clamp_float,
};
use crate::questify::{
    Questify,
    model::{status_completed, status_from_body, status_progress},
};

#[derive(Clone, Debug)]
pub(super) struct Play {
    pub(super) target: f64,
    pub(super) application_id: Option<Snowflake>,
    pub(super) progress: f64,
    pub(super) terminal: bool,
    pub(super) attempts_left: u32,
    pub(super) retry_at: Option<Timestamp>,
    pub(super) next_beat_at: Option<Timestamp>,
}

pub(super) fn drive_play(
    id: Snowflake,
    waiting: &mut bool,
    play: &mut Play,
    now: Timestamp,
) -> Step {
    if *waiting {
        return Step::Idle;
    }

    if let Some(at) = play.retry_at {
        if now < at {
            return Step::Wake(at);
        }

        play.retry_at = None;
    }

    if let Some(at) = play.next_beat_at {
        if now < at {
            return Step::Wake(at);
        }

        play.next_beat_at = None;
    }

    let mut body = Map::new();

    if let Some(app) = play.application_id {
        body.insert("application_id".to_owned(), app.json());
    }

    body.insert("terminal".to_owned(), Value::Bool(play.terminal));
    body.insert("stack_trace".to_owned(), Value::String(String::new()));

    let fetch = Fetch::discord(Method::POST, format!("/quests/{id}/heartbeat"))
        .json(Value::Object(body))
        .tagged(format!("heartbeat:{id}"));

    *waiting = true;

    Step::Send(Box::new(fetch))
}

impl Questify {
    pub(super) fn play_on_fetch(&mut self, id: Snowflake, fetched: &Fetched, now: Timestamp) {
        let response = fetched.response();
        let success = response.is_some_and(|response| response.is_success());
        let body = response
            .filter(|response| response.is_success())
            .and_then(|response| response.json());
        let status = body.as_ref().and_then(status_from_body);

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
            task,
            progress,
            phase,
            ..
        } = entry;
        let Phase::Play(play) = phase else {
            return;
        };

        if success {
            play.attempts_left = HEARTBEAT_ATTEMPTS;
            play.retry_at = None;

            if let Some(status) = &status {
                let completed = status_completed(status);
                let reported = status_progress(status, &task.task_type)
                    .unwrap_or(play.progress)
                    .max(play.progress);
                let clamped = clamp_float(reported.min(play.target));

                play.progress = clamped;
                *progress = Some(clamped);

                if play.terminal || completed || clamped >= play.target {
                    if play.terminal {
                        finish = Some(true);
                        *progress = Some(play.target);
                    } else {
                        play.terminal = true;
                        play.next_beat_at = None;
                    }
                } else {
                    let remaining_ms = ((play.target - clamped).max(0.0) * 1000.0).ceil() as i64;
                    let wait = if remaining_ms <= MAX_PLAY_HEARTBEAT_MILLIS {
                        remaining_ms + PLAY_HEARTBEAT_BUFFER_MILLIS
                    } else {
                        MAX_PLAY_HEARTBEAT_MILLIS
                    };

                    play.next_beat_at = Some(Timestamp::from_unix_millis(now.unix_millis + wait));
                }
            } else if play.terminal {
                finish = Some(true);
                *progress = Some(play.target);
            } else {
                play.next_beat_at = Some(Timestamp::from_unix_millis(
                    now.unix_millis + MAX_PLAY_HEARTBEAT_MILLIS,
                ));
            }
        } else {
            if play.attempts_left > 1 {
                play.attempts_left -= 1;
                play.retry_at = Some(Timestamp::from_unix_millis(
                    now.unix_millis + RETRY_DELAY_MILLIS,
                ));
            } else {
                finish = Some(false);
            }
        }

        if let Some(success) = finish {
            self.finish_entry(id, success, now);
        } else {
            self.completion.dirty = true;
        }
    }
}
