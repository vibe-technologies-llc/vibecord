mod achievement;
mod play;
mod report;
mod saved;
mod watch;

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use http::Method;
use serde_json::{Map, Value, json};
use vibecord_plugin_api::{
    Dispatch, Effect, Fetch, Fetched, HookContext, Notice, PluginSettings, Snowflake, Timestamp,
};

use self::{
    achievement::{Achievement, AchievementStep, achievement_fail, drive_achievement},
    play::{Play, drive_play},
    saved::ResumeRecord,
    watch::{ReportKind, Watch, WatchAction, WatchReport, drive_watch},
};
use super::{
    FETCH_TAG, FETCH_TRIGGER, Questify,
    consoles::LinkedConsoles,
    model::{
        Kind, Quest, TaskInfo, WATCH_VIDEO, WATCH_VIDEO_ON_MOBILE, completable_tasks,
        status_completed, status_from_body, status_like,
    },
    settings::Automation,
};
use crate::background;

const VIDEO_LEEWAY_SECONDS: f64 = 24.0;

const RESUME_EXPIRY_MILLIS: i64 = 60 * 60 * 1000;

const COMPLETION_RECENT_MILLIS: i64 = 5_000;

const ENROLL_DELAY_MILLIS: i64 = 1_000;

const RETRY_DELAY_MILLIS: i64 = 2_500;

const WATCH_TICK_MILLIS: i64 = 250;

const MAX_PLAY_HEARTBEAT_MILLIS: i64 = 60_000;

const PLAY_HEARTBEAT_BUFFER_MILLIS: i64 = 1_000;

const MIN_STAGGER_MILLIS: i64 = 5_000;

const MAX_STAGGER_MILLIS: i64 = 180_000;

const MAX_ENROLL_FAILURES: u32 = 3;

const WATCH_REPORT_ATTEMPTS: u32 = 3;

const HEARTBEAT_ATTEMPTS: u32 = 3;

const REFRESH_DELAY_MILLIS: u64 = 10_000;

const QUEST_LOCATION_HOME: u64 = 11;

const QUEST_COMPLETED_TITLE: &str = "Quest Completed!";

const QUEST_STARTED_TITLE: &str = "Quest started";

const QUEST_ACCEPTED_TITLE: &str = "Quest accepted";

const QUEST_STOPPED_TITLE: &str = "Quest not completed";

const STATUS_UPDATE_EVENT: &str = "QUESTS_USER_STATUS_UPDATE";

const QUEST_LISTING_ROUTE: &str = "/quests/@me";

const CONNECTIONS_UPDATE_EVENT: &str = "USER_CONNECTIONS_UPDATE";

const CONNECTIONS_ROUTE: &str = "/users/@me/connections";

const CONNECTIONS_TAG: &str = "connections";

#[derive(Debug, Default)]
struct Plan {
    enrol: bool,
    task: Option<(TaskInfo, Kind)>,
}

impl Plan {
    fn is_empty(&self) -> bool {
        !self.enrol && self.task.is_none()
    }
}

fn clamp_float(value: f64) -> f64 {
    (value * 1_000_000.0).round() / 1_000_000.0
}

fn random_between(min: f64, max: f64) -> f64 {
    clamp_float(min + fastrand::f64() * (max - min))
}

fn number_value(value: f64) -> Value {
    if value.fract() == 0.0 {
        json!(value as i64)
    } else {
        json!(value)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Source {
    Auto,
    Resume,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EntryStatus {
    Queued,
    Running,
}

#[derive(Clone, Debug)]
struct Entry {
    task: TaskInfo,
    kind: Kind,
    source: Source,
    status: EntryStatus,
    progress: Option<f64>,
    waiting: bool,
    stopping: bool,
    phase: Phase,
}

#[derive(Clone, Debug)]
enum Phase {
    Queued,
    Watch(Watch),
    Play(Play),
    Achievement(Achievement),
}

#[derive(Default)]
pub(super) struct CompletionState {
    settings: Automation,
    consoles: LinkedConsoles,
    account: Option<Snowflake>,
    quests: BTreeMap<Snowflake, Value>,
    entries: BTreeMap<Snowflake, Entry>,
    queue: VecDeque<Snowflake>,
    batch: VecDeque<Snowflake>,
    batch_in_flight: Option<Snowflake>,
    batch_failures: u32,
    failed_enrollments: BTreeSet<Snowflake>,
    next_batch_at: Option<Timestamp>,
    stagger_until: Option<Timestamp>,
    resume: BTreeMap<Snowflake, ResumeRecord>,
    rate_limits: BTreeMap<Snowflake, Timestamp>,
    locally_enrolled: BTreeSet<Snowflake>,
    notified: BTreeSet<Snowflake>,
    wake_deadline: Option<Timestamp>,
    dirty: bool,
    refresh_pending: bool,
    resume_checked_for: Option<Snowflake>,
    resume_stale: bool,
    status_updates: Vec<Value>,
}

impl CompletionState {
    pub(super) fn is_dirty(&self) -> bool {
        self.dirty
    }

    pub(super) fn clear_dirty(&mut self) {
        self.dirty = false;
    }

    fn is_enrolled(&self, id: Snowflake, quest: &Quest<'_>) -> bool {
        quest.is_enrolled() || self.locally_enrolled.contains(&id)
    }

    fn absorb_status(&mut self, id: Snowflake, status: &Value, now: Timestamp) -> Option<String> {
        let object = status.as_object()?;

        if object.is_empty() {
            return None;
        }

        let name = self
            .quests
            .get(&id)
            .map(|quest| Quest(quest).short_name())
            .unwrap_or_else(|| "A".to_owned());
        let quest = self.quests.get_mut(&id)?;
        let root = quest.as_object_mut()?;
        let user = root
            .entry("user_status")
            .or_insert_with(|| Value::Object(Map::new()));

        if !user.is_object() {
            *user = Value::Object(Map::new());
        }

        if let Some(user) = user.as_object_mut() {
            for (key, value) in object {
                user.insert(key.clone(), value.clone());
            }
        }

        let completed = object
            .get("completed_at")
            .filter(|value| !value.is_null())
            .and_then(Value::as_str)
            .and_then(Timestamp::parse_iso8601);
        let claimed = object
            .get("claimed_at")
            .is_some_and(|value| !value.is_null());

        if completed.is_some_and(|at| now.unix_millis - at.unix_millis <= COMPLETION_RECENT_MILLIS)
            && !claimed
            && self.settings.notify_complete
            && self.notified.insert(id)
        {
            return Some(name);
        }

        None
    }

    fn absorb_body(&mut self, id: Snowflake, body: &Value, now: Timestamp) -> Option<String> {
        let status = status_from_body(body)?;
        let completed = self.absorb_status(id, &status, now);

        self.queue_status_update(id);

        completed
    }

    fn queue_status_update(&mut self, id: Snowflake) {
        let Some(mut status) = self
            .quests
            .get(&id)
            .and_then(|quest| quest.get("user_status"))
            .filter(|status| status.as_object().is_some_and(|status| !status.is_empty()))
            .cloned()
        else {
            return;
        };

        if let Some(status) = status.as_object_mut() {
            status
                .entry("quest_id")
                .or_insert_with(|| Value::String(id.to_string()));

            if let Some(account) = self.account {
                status
                    .entry("user_id")
                    .or_insert_with(|| Value::String(account.to_string()));
            }
        }

        self.status_updates.push(status);
    }

    pub(super) fn take_status_dispatches(&mut self) -> Vec<Dispatch> {
        self.status_updates
            .drain(..)
            .map(|status| {
                Dispatch::new(STATUS_UPDATE_EVENT, None, json!({ "user_status": status }))
            })
            .collect()
    }

    fn enrollment_blocked_until(&mut self, now: Timestamp) -> Option<Timestamp> {
        let account = self.account?;

        match self.rate_limits.get(&account).copied() {
            Some(until) if until > now => Some(until),

            Some(_) => {
                self.rate_limits.remove(&account);
                self.dirty = true;
                None
            }

            None => None,
        }
    }

    fn block_enrollment(&mut self, until: Timestamp) {
        let Some(account) = self.account else {
            return;
        };

        let entry = self.rate_limits.entry(account).or_insert(until);

        if until > *entry {
            *entry = until;
        }

        self.dirty = true;
    }
}

#[derive(Debug)]
enum Step {
    Send(Box<Fetch>),
    Wake(Timestamp),
    Finish(bool),
    Idle,
}

impl Questify {
    pub(super) fn configure_completion(&mut self, settings: &PluginSettings) {
        let next = Automation::from_settings(settings);
        let previous = &self.completion.settings;
        let was_enabled = previous.any();
        let was_resume = previous.resume_interrupted;
        let was_stagger = previous.stagger_sequential;

        let changed = *previous != next;

        if !next.any() {
            self.completion.batch.clear();
            self.completion.next_batch_at = None;
        }

        if was_stagger && !next.stagger_sequential {
            self.completion.stagger_until = None;
        }

        let now_enabled = next.any();
        let now_resume = next.resume_interrupted;

        self.completion.settings = next;
        self.cancel_unwanted_entries();

        if now_enabled && (!was_enabled || changed) {
            self.completion.refresh_pending = true;
            self.effects.push(Effect::Timer {
                after_millis: REFRESH_DELAY_MILLIS,
            });
        }

        if was_resume
            && !now_resume
            && let Some(account) = self.completion.account
            && self.completion.resume.remove(&account).is_some()
        {
            self.completion.dirty = true;
        }

        if !was_resume && now_resume {
            self.completion.resume_checked_for = None;
        }
    }

    fn may_automate(&self, quest: &Quest<'_>, now: Timestamp) -> bool {
        !quest.is_claimed()
            && !quest.is_completed()
            && !quest.has_ended(now)
            && quest.has_started(now)
            && !self.filters.keeps_from_automation(quest)
    }

    fn completable_task(
        &self,
        quest: &Quest<'_>,
        runs: impl Fn(&str) -> bool,
    ) -> Option<(TaskInfo, Kind)> {
        if quest.needs_every_task() && quest.task_types().len() > 1 {
            return None;
        }

        completable_tasks()
            .filter(|task| {
                runs(task.name)
                    && !self.filters.hides_task(task.name)
                    && self.completion.settings.completes(quest, task.name)
            })
            .find_map(|task| Some((quest.task_info(task.name)?, task.completes_as?)))
    }

    fn plan(&self, id: Snowflake, quest: &Value, now: Timestamp) -> Plan {
        self.plan_running(id, quest, now, |task| {
            self.completion.consoles.can_run(task)
        })
    }

    fn lacks_console(&self, id: Snowflake, quest: &Value, now: Timestamp) -> bool {
        let with_linked = self.plan_running(id, quest, now, |task| {
            self.completion.consoles.may_run(task)
        });

        with_linked.is_empty() && !self.plan_running(id, quest, now, |_| true).is_empty()
    }

    fn plan_running(
        &self,
        id: Snowflake,
        quest: &Value,
        now: Timestamp,
        runs: impl Fn(&str) -> bool,
    ) -> Plan {
        let quest = Quest(quest);

        if !self.completion.settings.any() || !self.may_automate(&quest, now) {
            return Plan::default();
        }

        let enrolled = self.completion.is_enrolled(id, &quest);
        let completable = self.completable_task(&quest, &runs);
        let wanted = !self.completion.settings.complete || completable.is_some();

        let enrol = !enrolled
            && self.completion.settings.enrol
            && quest.enrolment_compatible(runs)
            && wanted;

        let task = (enrolled || enrol).then_some(completable).flatten();

        Plan { enrol, task }
    }

    fn auto_completable(&self, id: Option<Snowflake>, quest: &Quest<'_>) -> bool {
        let enrolled = id.is_some_and(|id| self.completion.is_enrolled(id, quest));

        let may_run = |task: &str| self.completion.consoles.may_run(task);

        (enrolled || quest.enrolment_compatible(may_run))
            && self.completable_task(quest, may_run).is_some()
    }

    fn still_wanted(&self, id: Snowflake, entry: &Entry) -> bool {
        let Some(quest) = self.completion.quests.get(&id) else {
            return true;
        };
        let quest = Quest(quest);
        let task = entry.task.task_type.as_str();

        entry.stopping
            || (!self.filters.keeps_from_automation(&quest)
                && !self.filters.hides_task(task)
                && self.completion.consoles.may_run(task)
                && self.completion.settings.completes(&quest, task))
    }

    fn cancel_unwanted_entries(&mut self) {
        let unwanted: Vec<Snowflake> = self
            .completion
            .entries
            .iter()
            .filter(|(id, entry)| !self.still_wanted(**id, entry))
            .map(|(id, _)| *id)
            .collect();

        if unwanted.is_empty() {
            return;
        }

        for id in unwanted {
            self.cancel_entry(id);
        }

        self.effects.push(Effect::Timer { after_millis: 1 });
    }

    fn cancel_entry(&mut self, id: Snowflake) {
        self.completion.queue.retain(|queued| *queued != id);

        let Some(entry) = self.completion.entries.get_mut(&id) else {
            return;
        };

        if entry.status == EntryStatus::Running
            && let Phase::Achievement(achievement) = &mut entry.phase
        {
            entry.stopping = true;

            if entry.waiting || achievement_fail(achievement).is_none() {
                return;
            }
        }

        self.completion.entries.remove(&id);
        self.completion.dirty = true;
        self.completion.resume_stale = true;
    }

    pub(super) fn learn_consoles(&mut self, accounts: &Value, now: Timestamp) {
        self.completion.consoles.learn(accounts);
        self.cancel_unwanted_entries();
        self.enqueue_batch(now);
    }

    fn ask_for_consoles(&mut self, now: Timestamp) {
        let needed = self.completion.settings.any()
            && self
                .completion
                .quests
                .values()
                .map(Quest)
                .any(|quest| quest.needs_console() && self.may_automate(&quest, now));

        if needed && self.completion.consoles.start_asking() {
            background::queue(
                &mut self.effects,
                vec![Fetch::discord(Method::GET, CONNECTIONS_ROUTE).tagged(CONNECTIONS_TAG)],
            );
        }
    }

    pub(super) fn listing_hides(&self, quest: &Value, now: Timestamp) -> bool {
        let wrapped = Quest(quest);

        if self.filters.hides(&wrapped, now) {
            return true;
        }

        if !self.completion.settings.hide_non_auto_completable {
            return false;
        }

        let active = wrapped
            .id()
            .is_some_and(|id| self.completion.entries.contains_key(&id));

        if active || wrapped.has_progress() || wrapped.is_claimed() || wrapped.has_ended(now) {
            return false;
        }

        !self.auto_completable(wrapped.id(), &wrapped)
    }

    pub(super) fn inject_mobile_video_tasks(&self, listing: &mut Value) {
        let Some(quests) = listing.get_mut("quests").and_then(Value::as_array_mut) else {
            return;
        };

        for quest in quests {
            let inject = self.completion.settings.offers_desktop_video(&Quest(quest));

            if !inject {
                continue;
            }

            let Some(tasks) = quest
                .pointer_mut("/config/task_config_v2/tasks")
                .and_then(Value::as_object_mut)
            else {
                continue;
            };

            if tasks.contains_key(WATCH_VIDEO) {
                continue;
            }

            let Some(mobile) = tasks.get(WATCH_VIDEO_ON_MOBILE).cloned() else {
                continue;
            };
            let mut desktop = mobile;

            if let Some(desktop) = desktop.as_object_mut() {
                desktop.insert("type".to_owned(), Value::String(WATCH_VIDEO.to_owned()));
            }

            tasks.insert(WATCH_VIDEO.to_owned(), desktop);
        }
    }

    pub(super) fn observe_completion_listing(
        &mut self,
        account: Snowflake,
        quests: &[Value],
        now: Timestamp,
    ) {
        if self.completion.account != Some(account) {
            self.completion.account = Some(account);
            self.completion.quests.clear();
            self.completion.entries.clear();
            self.completion.queue.clear();
            self.completion.batch.clear();
            self.completion.batch_in_flight = None;
            self.completion.batch_failures = 0;
            self.completion.failed_enrollments.clear();
            self.completion.next_batch_at = None;
            self.completion.stagger_until = None;
            self.completion.locally_enrolled.clear();
            self.completion.notified.clear();
            self.completion.wake_deadline = None;
            self.completion.resume_checked_for = None;
            self.completion.dirty = true;
        }

        self.completion.quests = quests
            .iter()
            .filter_map(|quest| Some((Quest(quest).id()?, quest.clone())))
            .collect();
        self.completion
            .locally_enrolled
            .retain(|id| self.completion.quests.contains_key(id));
        self.completion
            .batch
            .retain(|id| self.completion.quests.contains_key(id));

        if self.completion.resume_checked_for != Some(account) {
            self.completion.resume_checked_for = Some(account);
            self.restore_resume(account, now);
        }

        self.completion.refresh_pending = false;
        self.cancel_unwanted_entries();
        self.enqueue_batch(now);
        self.ask_for_consoles(now);
    }

    fn batch_action(&self, id: Snowflake, quest: &Value, now: Timestamp) -> (bool, bool) {
        let plan = self.plan(id, quest, now);
        let complete = plan.task.is_some() && !self.completion.entries.contains_key(&id);

        (plan.enrol, complete)
    }

    fn enqueue_batch(&mut self, now: Timestamp) {
        if !self.completion.settings.any() {
            return;
        }

        if self.completion.batch.is_empty() && self.completion.batch_in_flight.is_none() {
            self.completion.batch_failures = 0;
            self.completion.failed_enrollments.clear();
        }

        let in_flight = self.completion.batch_in_flight;
        let existing_batch: BTreeSet<Snowflake> = self.completion.batch.iter().copied().collect();

        let mut candidates: Vec<(i64, Snowflake)> = self
            .completion
            .quests
            .iter()
            .filter_map(|(id, quest)| {
                if self.completion.entries.contains_key(id)
                    || in_flight == Some(*id)
                    || existing_batch.contains(id)
                    || self.completion.failed_enrollments.contains(id)
                {
                    return None;
                }

                let (enroll, complete) = self.batch_action(*id, quest, now);

                if !enroll && !complete {
                    return None;
                }

                Some((Quest(quest).expires_at(), *id))
            })
            .collect();

        candidates.sort();

        for (_, id) in candidates {
            if !self.completion.batch.contains(&id) {
                self.completion.batch.push_back(id);
            }
        }
    }

    fn create_entry(
        &mut self,
        quest: &Value,
        id: Snowflake,
        task: TaskInfo,
        kind: Kind,
        source: Source,
        now: Timestamp,
    ) {
        if self.completion.entries.contains_key(&id) {
            return;
        }

        let progress = Quest(quest).stored_progress(&task.task_type, task.target);

        self.completion.entries.insert(
            id,
            Entry {
                task,
                kind,
                source,
                status: EntryStatus::Queued,
                progress,
                waiting: false,
                stopping: false,
                phase: Phase::Queued,
            },
        );
        self.completion.queue.push_back(id);
        self.sync_resume(now);
        self.completion.dirty = true;
    }

    pub(super) fn completion_wants_dispatch(&self, name: &str) -> bool {
        match name {
            STATUS_UPDATE_EVENT
            | "QUESTS_USER_COMPLETION_UPDATE"
            | "READY"
            | CONNECTIONS_UPDATE_EVENT => true,
            FETCH_TRIGGER => self.completion.settings.any() && self.completion.refresh_pending,
            _ => false,
        }
    }

    pub(super) fn completion_on_dispatch(
        &mut self,
        context: HookContext<'_>,
        event: &mut Dispatch,
    ) {
        let now = context.now;

        match event.name.as_str() {
            "READY" => {
                self.completion.consoles = LinkedConsoles::from_ready(&event.data);

                if context.session.user_id.is_some() && self.completion.settings.any() {
                    self.completion.refresh_pending = false;
                    self.last_fetch = Some(now);
                    background::queue(
                        &mut self.effects,
                        vec![Fetch::discord(Method::GET, QUEST_LISTING_ROUTE).tagged(FETCH_TAG)],
                    );
                }
            }

            CONNECTIONS_UPDATE_EVENT => {
                self.completion.consoles = LinkedConsoles::default();
                self.ask_for_consoles(now);
            }

            FETCH_TRIGGER => {
                if context.session.user_id.is_some() && self.completion.refresh_pending {
                    self.completion.refresh_pending = false;
                    self.last_fetch = Some(now);
                    background::queue(
                        &mut self.effects,
                        vec![Fetch::discord(Method::GET, QUEST_LISTING_ROUTE).tagged(FETCH_TAG)],
                    );
                }
            }

            STATUS_UPDATE_EVENT | "QUESTS_USER_COMPLETION_UPDATE" => {
                self.handle_quest_status_event(&event.data, now);
            }

            _ => {}
        }

        self.advance_completion(now);
    }

    fn handle_quest_status_event(&mut self, data: &Value, now: Timestamp) {
        let status = status_from_body(data).or_else(|| status_like(data).then(|| data.clone()));
        let Some(status) = status else {
            return;
        };
        let id = status
            .get("quest_id")
            .and_then(Snowflake::from_json)
            .or_else(|| Snowflake::field(data, "quest_id"))
            .or_else(|| Snowflake::field(&status, "id"));

        let Some(id) = id else {
            return;
        };

        if let Some(name) = self.completion.absorb_status(id, &status, now) {
            self.effects.push(Effect::Notify(Notice::new(
                QUEST_COMPLETED_TITLE,
                format!("The {name} Quest has completed."),
            )));
        }

        if status_completed(&status) && self.completion.entries.contains_key(&id) {
            self.finish_entry(id, true, now);
        }
    }

    pub(super) fn completion_on_timer(&mut self, context: HookContext<'_>) {
        let now = context.now;

        if self.completion.refresh_pending && context.session.user_id.is_some() {
            self.completion.refresh_pending = false;
            self.last_fetch = Some(now);
            background::queue(
                &mut self.effects,
                vec![Fetch::discord(Method::GET, QUEST_LISTING_ROUTE).tagged(FETCH_TAG)],
            );
        }

        if self
            .completion
            .wake_deadline
            .is_some_and(|deadline| deadline <= now)
        {
            self.completion.wake_deadline = None;
        }

        self.advance_completion(now);
    }

    pub(super) fn completion_on_fetches(&mut self, context: HookContext<'_>, fetched: &[Fetched]) {
        for item in fetched {
            let tag = item.fetch.tag.clone();

            if tag == FETCH_TAG {
                continue;
            }

            if tag == CONNECTIONS_TAG {
                self.consoles_on_fetch(item, context.now);
                continue;
            }

            if let Some(id) = tag_quest(&tag, "enroll:") {
                self.enroll_on_fetch(id, item, context.now);
                continue;
            }

            if let Some(id) = tag_quest(&tag, "video:") {
                self.watch_on_fetch(id, item, context.now);
                continue;
            }

            if let Some(id) = tag_quest(&tag, "heartbeat:") {
                self.play_on_fetch(id, item, context.now);
                continue;
            }

            if let Some(rest) = tag.strip_prefix("ach:")
                && let Some((id, _)) = rest.split_once(':')
                && let Ok(id) = id.parse::<Snowflake>()
            {
                self.achievement_on_fetch(id, item, context.now);
            }
        }
    }

    fn consoles_on_fetch(&mut self, fetched: &Fetched, now: Timestamp) {
        match fetched.success().and_then(|response| response.json()) {
            Some(accounts) if accounts.is_array() => self.learn_consoles(&accounts, now),
            _ => self.completion.consoles.asking_failed(),
        }
    }

    fn enroll_on_fetch(&mut self, id: Snowflake, fetched: &Fetched, now: Timestamp) {
        if self.completion.batch_in_flight == Some(id) {
            self.completion.batch_in_flight = None;
        }

        if let Some(response) = fetched.success() {
            self.completion.locally_enrolled.insert(id);
            self.completion.batch_failures = 0;

            if let Some(body) = response.json()
                && let Some(name) = self.completion.absorb_body(id, &body, now)
            {
                self.effects.push(Effect::Notify(Notice::new(
                    QUEST_COMPLETED_TITLE,
                    format!("The {name} Quest has completed."),
                )));
            }

            let quest = self.completion.quests.get(&id).cloned();
            let task = quest
                .as_ref()
                .and_then(|quest| self.plan(id, quest, now).task);

            match (quest, task) {
                (Some(quest), Some((task, kind))) => {
                    self.create_entry(&quest, id, task, kind, Source::Auto, now);
                }

                (Some(quest), None) => {
                    let body = format!("Questify accepted {}.", Quest(&quest).display_name());

                    self.notify_progress(QUEST_ACCEPTED_TITLE, body);
                }

                (None, _) => {}
            }

            if !self.completion.batch.is_empty() {
                self.completion.next_batch_at = Some(Timestamp::from_unix_millis(
                    now.unix_millis + ENROLL_DELAY_MILLIS,
                ));
            }

            self.completion.dirty = true;
            return;
        }

        let response = fetched.response();
        let status = response.map(|response| response.status);
        let retry_after = response.and_then(|response| {
            let body = response.json()?;

            body.get("retry_after")
                .or_else(|| body.get("retryAfter"))
                .and_then(Value::as_f64)
                .filter(|seconds| *seconds > 0.0)
        });

        if status == Some(429) {
            if let Some(seconds) = retry_after {
                let until =
                    Timestamp::from_unix_millis(now.unix_millis + (seconds * 1000.0).ceil() as i64);

                self.completion.block_enrollment(until);
                self.completion.batch.push_front(id);
                self.completion.next_batch_at = Some(until);
            } else {
                self.completion.batch.clear();
            }

            return;
        }

        if status.is_none() {
            self.completion.batch.clear();
            self.completion.batch_failures = 0;
            return;
        }

        self.completion.failed_enrollments.insert(id);
        self.completion.batch_failures += 1;

        if self.completion.batch_failures >= MAX_ENROLL_FAILURES {
            self.completion.batch.clear();
            self.completion.batch_failures = 0;
        } else if !self.completion.batch.is_empty() {
            self.completion.next_batch_at = Some(Timestamp::from_unix_millis(
                now.unix_millis + ENROLL_DELAY_MILLIS,
            ));
        }
    }

    pub(super) fn advance_completion(&mut self, now: Timestamp) {
        let mut earliest: Option<Timestamp> = None;

        if self.completion.resume_stale {
            self.completion.resume_stale = false;
            self.sync_resume(now);
        }

        for _ in 0..8 {
            let mut changed = false;
            let (deadline, did_change) = self.drive_batch(now);

            earliest = merge_deadline(earliest, deadline);
            changed |= did_change;

            let (deadline, did_change) = self.drive_queue(now);

            earliest = merge_deadline(earliest, deadline);
            changed |= did_change;

            let ids: Vec<Snowflake> = self.completion.entries.keys().copied().collect();

            for id in ids {
                let (deadline, did_change) = self.drive_entry(id, now);

                earliest = merge_deadline(earliest, deadline);
                changed |= did_change;
            }

            if !changed {
                break;
            }
        }

        if let Some(deadline) = earliest
            && deadline > now
            && self
                .completion
                .wake_deadline
                .is_none_or(|existing| deadline < existing)
        {
            self.completion.wake_deadline = Some(deadline);

            let after_millis = (deadline.unix_millis - now.unix_millis).max(1) as u64;

            self.effects.push(Effect::Timer { after_millis });
        }
    }

    fn drive_batch(&mut self, now: Timestamp) -> (Option<Timestamp>, bool) {
        if self.completion.batch_in_flight.is_some() {
            return (None, false);
        }

        if let Some(at) = self.completion.next_batch_at {
            if now < at {
                return (Some(at), false);
            }

            self.completion.next_batch_at = None;
        }

        let mut changed = false;

        loop {
            let Some(id) = self.completion.batch.pop_front() else {
                return (None, changed);
            };

            if self.completion.entries.contains_key(&id) {
                changed = true;
                continue;
            }

            let Some(quest) = self.completion.quests.get(&id).cloned() else {
                changed = true;
                continue;
            };

            let (enroll, complete) = self.batch_action(id, &quest, now);

            if !enroll && !complete {
                changed = true;
                continue;
            }

            if !enroll {
                if complete && let Some((task, kind)) = self.plan(id, &quest, now).task {
                    self.create_entry(&quest, id, task, kind, Source::Auto, now);
                }

                if self.completion.batch.is_empty() {
                    return (None, true);
                }

                let next = Timestamp::from_unix_millis(now.unix_millis + ENROLL_DELAY_MILLIS);

                self.completion.next_batch_at = Some(next);

                return (Some(next), true);
            }

            if let Some(until) = self.completion.enrollment_blocked_until(now) {
                self.completion.batch.push_front(id);

                return (Some(until), changed);
            }

            let mut body = Map::new();

            body.insert("location".to_owned(), Value::from(QUEST_LOCATION_HOME));

            for key in ["metadata_sealed", "traffic_metadata_sealed"] {
                if let Some(value) = quest.get(key).filter(|value| value.is_string()) {
                    body.insert(key.to_owned(), value.clone());
                }
            }

            self.completion.batch_in_flight = Some(id);
            self.effects.push(Effect::Fetch(vec![
                Fetch::discord(Method::POST, format!("/quests/{id}/enroll"))
                    .json(Value::Object(body))
                    .tagged(format!("enroll:{id}")),
            ]));

            return (None, true);
        }
    }

    fn drive_queue(&mut self, now: Timestamp) -> (Option<Timestamp>, bool) {
        let mut changed = false;
        let mut kept = VecDeque::new();

        while let Some(id) = self.completion.queue.pop_front() {
            let valid = self.completion.entries.get(&id).is_some_and(|entry| {
                entry.status == EntryStatus::Queued
                    && self.queued_entry_valid(id, &entry.task.task_type, now)
            });

            if valid {
                kept.push_back(id);
            } else {
                self.completion.entries.remove(&id);
                changed = true;
            }
        }

        self.completion.queue = kept;

        if changed {
            self.sync_resume(now);
            self.completion.dirty = true;
        }

        if self.completion.queue.is_empty() {
            return (None, changed);
        }

        if self.completion.settings.simultaneous {
            while let Some(id) = self.completion.queue.pop_front() {
                if self.start_entry(id, now) {
                    changed = true;
                }
            }

            return (None, changed);
        }

        if self
            .completion
            .entries
            .values()
            .any(|entry| entry.status == EntryStatus::Running)
        {
            return (None, changed);
        }

        if let Some(until) = self.completion.stagger_until {
            if now < until {
                return (Some(until), changed);
            }

            self.completion.stagger_until = None;
        }

        if let Some(id) = self.completion.queue.pop_front() {
            changed |= self.start_entry(id, now);
        }

        (None, changed)
    }

    fn queued_entry_valid(&self, id: Snowflake, task_type: &str, now: Timestamp) -> bool {
        self.completion.quests.get(&id).is_some_and(|quest| {
            self.plan(id, quest, now)
                .task
                .is_some_and(|(task, _)| task.task_type == task_type)
        })
    }

    fn start_entry(&mut self, id: Snowflake, now: Timestamp) -> bool {
        let Some(quest) = self.completion.quests.get(&id).cloned() else {
            self.completion.entries.remove(&id);

            return true;
        };
        let Some(entry) = self.completion.entries.get(&id) else {
            return false;
        };

        if entry.status != EntryStatus::Queued {
            return false;
        }

        let Some((phase, progress)) = self.begin_phase(&quest, entry, now) else {
            self.completion.entries.remove(&id);
            self.sync_resume(now);
            self.completion.dirty = true;

            return true;
        };

        let started = started_notice(&quest, entry, progress);

        if let Some(entry) = self.completion.entries.get_mut(&id) {
            entry.status = EntryStatus::Running;
            entry.phase = phase;
            entry.progress = progress;
            entry.waiting = false;
        }

        self.notify_progress(QUEST_STARTED_TITLE, started);
        self.sync_resume(now);
        self.completion.dirty = true;

        true
    }

    fn begin_phase(
        &self,
        quest: &Value,
        entry: &Entry,
        now: Timestamp,
    ) -> Option<(Phase, Option<f64>)> {
        let wrapped = Quest(quest);
        let target = entry.task.target;

        let stored = wrapped
            .stored_progress(&entry.task.task_type, target)
            .unwrap_or(0.0)
            .max(0.0);

        match entry.kind {
            Kind::Watch => {
                let leeway = if self.completion.settings.complete_video_quicker {
                    VIDEO_LEEWAY_SECONDS
                } else {
                    0.0
                };
                let completion_target = (target - leeway).max(0.0);
                let reported_target = target;
                let enrolled_at = wrapped
                    .status("enrolled_at")
                    .and_then(Value::as_str)
                    .and_then(Timestamp::parse_iso8601)
                    .unwrap_or(now);
                let initial = if self.completion.settings.complete_video_quicker {
                    let elapsed =
                        ((now.unix_millis - enrolled_at.unix_millis) as f64 / 1000.0).max(0.0);

                    clamp_float(elapsed.max(1.0))
                } else {
                    clamp_float(stored)
                };

                let displayed = clamp_float(initial.min(completion_target));
                let reported = clamp_float(initial.min(reported_target));
                let maximum_playback = reported.floor();
                let time_remaining = (completion_target - displayed).max(0.0);
                let progress_to_cover = (reported_target - reported).max(0.0);

                let speed_factor = if time_remaining > 0.0 {
                    progress_to_cover / time_remaining
                } else {
                    0.0
                };
                let has_reported_initial = reported <= 0.0;
                let action = if time_remaining <= 0.0 {
                    WatchAction::Report(WatchReport {
                        kind: ReportKind::Final,
                        progress: clamp_float(reported_target.min(maximum_playback)),
                        attempts_left: WATCH_REPORT_ATTEMPTS,
                        retry_at: None,
                        next_threshold_after: None,
                    })
                } else if reported > 0.0 {
                    WatchAction::Report(WatchReport {
                        kind: ReportKind::Initial,
                        progress: clamp_float(reported_target.min(reported)),
                        attempts_left: WATCH_REPORT_ATTEMPTS,
                        retry_at: None,
                        next_threshold_after: None,
                    })
                } else {
                    WatchAction::Tick
                };

                Some((
                    Phase::Watch(Watch {
                        report_target: reported_target,
                        completion_target,
                        displayed,
                        reported,
                        maximum_playback,
                        next_threshold: 0.0,
                        has_reported_initial,
                        last_tick: now,
                        speed_factor,
                        action,
                    }),
                    Some(displayed),
                ))
            }

            Kind::Play => {
                let progress = clamp_float(stored.min(target));

                Some((
                    Phase::Play(Play {
                        target,
                        application_id: entry.task.application_id,
                        progress,
                        terminal: false,
                        attempts_left: HEARTBEAT_ATTEMPTS,
                        retry_at: None,
                        next_beat_at: None,
                    }),
                    Some(progress),
                ))
            }

            Kind::Achievement => {
                let app_id = entry.task.application_id.filter(|id| id.0 != 0)?;

                Some((
                    Phase::Achievement(Achievement {
                        app_id,
                        had_grant: false,
                        auth_code: None,
                        referrer: None,
                        token: None,
                        outcome: false,
                        step: AchievementStep::CheckGrant,
                    }),
                    Some(0.0),
                ))
            }
        }
    }

    fn drive_entry(&mut self, id: Snowflake, now: Timestamp) -> (Option<Timestamp>, bool) {
        let step = {
            let Some(entry) = self.completion.entries.get_mut(&id) else {
                return (None, false);
            };

            if entry.status != EntryStatus::Running || entry.waiting {
                return (None, false);
            }

            let Entry {
                waiting,
                progress,
                phase,
                task,
                ..
            } = entry;

            match phase {
                Phase::Queued => Step::Idle,
                Phase::Watch(watch) => drive_watch(id, waiting, progress, watch, now),
                Phase::Play(play) => drive_play(id, waiting, play, now),
                Phase::Achievement(ach) => drive_achievement(id, task.target, waiting, ach),
            }
        };

        match step {
            Step::Send(fetch) => {
                self.effects.push(Effect::Fetch(vec![*fetch]));

                (None, true)
            }

            Step::Wake(at) => (Some(at), false),

            Step::Finish(success) => {
                self.finish_entry(id, success, now);

                (None, true)
            }

            Step::Idle => (None, false),
        }
    }

    fn notify_progress(&mut self, title: &str, body: String) {
        if self.completion.settings.notify_progress {
            self.effects.push(Effect::Notify(Notice::new(title, body)));
        }
    }

    fn finish_entry(&mut self, id: Snowflake, success: bool, now: Timestamp) {
        let removed = self.completion.entries.remove(&id);

        self.completion.queue.retain(|queued| *queued != id);

        if removed
            .as_ref()
            .is_some_and(|entry| !success && !entry.stopping)
        {
            let name = self.completion.quests.get(&id).map_or_else(
                || "A quest".to_owned(),
                |quest| Quest(quest).display_name().to_owned(),
            );

            self.notify_progress(
                QUEST_STOPPED_TITLE,
                format!("Questify gave up on {name}: Discord did not accept its progress."),
            );
        }

        if removed.is_some() {
            self.completion.dirty = true;

            if !self.completion.settings.simultaneous
                && !self.completion.queue.is_empty()
                && self.completion.settings.stagger_sequential
            {
                let delay = (MIN_STAGGER_MILLIS as f64
                    + fastrand::f64() * (MAX_STAGGER_MILLIS - MIN_STAGGER_MILLIS) as f64)
                    .floor() as i64;

                self.completion.stagger_until =
                    Some(Timestamp::from_unix_millis(now.unix_millis + delay));
            }

            self.sync_resume(now);
        }
    }
}

fn started_notice(quest: &Value, entry: &Entry, progress: Option<f64>) -> String {
    let quest = Quest(quest);
    let name = quest.display_name();
    let left = (entry.task.target - progress.unwrap_or(0.0)).max(0.0);

    match entry.kind {
        Kind::Watch => format!(
            "Questify is watching the video of {name}, {} left.",
            report::duration(left)
        ),
        Kind::Play => format!(
            "Questify is playing for {name}, {} left.",
            report::duration(left)
        ),
        Kind::Achievement => format!("Questify is reaching the achievement of {name}."),
    }
}

fn tag_quest(tag: &str, prefix: &str) -> Option<Snowflake> {
    tag.strip_prefix(prefix)?.parse().ok()
}

fn merge_deadline(current: Option<Timestamp>, next: Option<Timestamp>) -> Option<Timestamp> {
    match (current, next) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    }
}
