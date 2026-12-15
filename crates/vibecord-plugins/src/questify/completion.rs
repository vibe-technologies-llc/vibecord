use std::collections::{BTreeMap, BTreeSet, VecDeque};

use http::Method;
use serde_json::{Map, Value, json};
use vibecord_plugin_api::{
    Dispatch, Effect, Fetch, Fetched, HookContext, Notice, PluginSettings, Snowflake, Timestamp,
    percent_decode,
};

use super::{
    AUTO_COMPLETE, AUTO_COMPLETE_COMBINATIONS, AUTO_ENROLL, COMPLETE_VIDEO_QUICKER, FETCH_TAG,
    FETCH_TRIGGER, HIDE_NON_AUTO_COMPLETABLE, MAKE_MOBILE_VIDEO_DESKTOP, NOTIFY_COMPLETE, Quest,
    Questify, RESUME_INTERRUPTED, SIMULTANEOUS_COMPLETE, STAGGER_SEQUENTIAL,
};
use crate::{background, encoding::percent_encode};

const AUTO_TASKS: [&str; 7] = [
    "WATCH_VIDEO",
    "WATCH_VIDEO_ON_MOBILE",
    "ACHIEVEMENT_IN_ACTIVITY",
    "PLAY_ACTIVITY",
    "PLAY_ON_DESKTOP",
    "PLAY_ON_PLAYSTATION",
    "PLAY_ON_XBOX",
];
const ALL_TASKS: [&str; 10] = [
    "WATCH_VIDEO",
    "WATCH_VIDEO_ON_MOBILE",
    "ACHIEVEMENT_IN_ACTIVITY",
    "ACHIEVEMENT_IN_GAME",
    "PLAY_ACTIVITY",
    "PLAY_ON_DESKTOP",
    "PLAY_ON_DESKTOP_V2",
    "PLAY_ON_PLAYSTATION",
    "PLAY_ON_XBOX",
    "STREAM_ON_DESKTOP",
];
const ENROLLMENT_TASKS: [&str; 8] = [
    "WATCH_VIDEO",
    "WATCH_VIDEO_ON_MOBILE",
    "ACHIEVEMENT_IN_ACTIVITY",
    "ACHIEVEMENT_IN_GAME",
    "PLAY_ACTIVITY",
    "PLAY_ON_DESKTOP",
    "PLAY_ON_PLAYSTATION",
    "PLAY_ON_XBOX",
];
const ALL_REWARDS: [u64; 5] = [1, 2, 3, 4, 5];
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
const QUEST_LISTING_ROUTE: &str = "/quests/@me";
const WATCH_VIDEO: &str = "WATCH_VIDEO";
const WATCH_VIDEO_ON_MOBILE: &str = "WATCH_VIDEO_ON_MOBILE";

#[derive(Clone, Debug, PartialEq)]
pub(super) struct CompletionSettings {
    auto_enroll: bool,
    auto_complete: bool,
    combinations: BTreeSet<(u64, String)>,
    complete_video_quicker: bool,
    make_mobile_video_desktop: bool,
    stagger_sequential: bool,
    simultaneous: bool,
    resume_interrupted: bool,
    hide_non_auto_completable: bool,
    notify_complete: bool,
}

impl Default for CompletionSettings {
    fn default() -> Self {
        Self {
            auto_enroll: false,
            auto_complete: false,
            combinations: BTreeSet::new(),
            complete_video_quicker: false,
            make_mobile_video_desktop: false,
            stagger_sequential: true,
            simultaneous: false,
            resume_interrupted: false,
            hide_non_auto_completable: false,
            notify_complete: true,
        }
    }
}

impl CompletionSettings {
    fn parse(settings: &PluginSettings) -> Self {
        Self {
            auto_enroll: settings.bool(AUTO_ENROLL),
            auto_complete: settings.bool(AUTO_COMPLETE),
            combinations: parse_combinations(settings.text(AUTO_COMPLETE_COMBINATIONS)),
            complete_video_quicker: settings.bool(COMPLETE_VIDEO_QUICKER),
            make_mobile_video_desktop: settings.bool(MAKE_MOBILE_VIDEO_DESKTOP),
            stagger_sequential: settings.bool(STAGGER_SEQUENTIAL),
            simultaneous: settings.bool(SIMULTANEOUS_COMPLETE),
            resume_interrupted: settings.bool(RESUME_INTERRUPTED),
            hide_non_auto_completable: settings.bool(HIDE_NON_AUTO_COMPLETABLE),
            notify_complete: settings.bool(NOTIFY_COMPLETE),
        }
    }

    fn any_automation(&self) -> bool {
        self.auto_enroll || self.auto_complete
    }

    fn task_enabled(&self, quest: &Value, task_type: &str) -> bool {
        if !is_auto_task_type(task_type) {
            return false;
        }

        let rewards = Quest(quest).reward_types();

        rewards
            .iter()
            .any(|reward| self.combinations.contains(&(*reward, task_type.to_owned())))
    }

    fn mobile_video_combo(&self, quest: &Value) -> bool {
        self.combinations
            .iter()
            .any(|(_, task)| task == WATCH_VIDEO_ON_MOBILE)
            && self.task_enabled(quest, WATCH_VIDEO_ON_MOBILE)
    }
}

fn parse_combinations(raw: &str) -> BTreeSet<(u64, String)> {
    let mut parsed = BTreeSet::new();

    if raw.trim().eq_ignore_ascii_case("all") {
        for reward in ALL_REWARDS {
            for task in AUTO_TASKS {
                parsed.insert((reward, task.to_owned()));
            }
        }

        return parsed;
    }

    for token in raw.split([',', '|', ';', ' ', '\n', '\t']) {
        let token = token.trim();

        if token.is_empty() {
            continue;
        }

        let lower = token.to_ascii_lowercase();

        if let Some(reward) = lower.strip_prefix("reward:") {
            if let Ok(reward) = reward.trim().parse::<u64>()
                && ALL_REWARDS.contains(&reward)
            {
                for task in AUTO_TASKS {
                    parsed.insert((reward, task.to_owned()));
                }
            }

            continue;
        }

        if let Some(task) = lower.strip_prefix("task:") {
            let task = task.trim().to_ascii_uppercase();

            if AUTO_TASKS.contains(&task.as_str()) {
                for reward in ALL_REWARDS {
                    parsed.insert((reward, task.clone()));
                }
            }

            continue;
        }

        let Some((first, second)) = token.split_once(':') else {
            continue;
        };
        let first = first.trim();
        let second = second.trim().to_ascii_uppercase();

        if let Ok(reward) = first.parse::<u64>()
            && ALL_REWARDS.contains(&reward)
        {
            for task in matching_tasks(&second) {
                parsed.insert((reward, task.to_owned()));
            }

            continue;
        }

        let task = first.to_ascii_uppercase();

        if let Ok(reward) = second.parse::<u64>()
            && ALL_REWARDS.contains(&reward)
        {
            for task in matching_tasks(&task) {
                parsed.insert((reward, task.to_owned()));
            }
        }
    }

    parsed
}

fn matching_tasks(prefix: &str) -> Vec<&'static str> {
    let exact = ALL_TASKS
        .iter()
        .copied()
        .filter(|task| *task == prefix)
        .collect::<Vec<_>>();

    if !exact.is_empty() {
        return exact;
    }

    if prefix.is_empty() {
        return Vec::new();
    }

    ALL_TASKS
        .iter()
        .copied()
        .filter(|task| task.starts_with(prefix))
        .collect()
}

fn is_auto_task_type(task_type: &str) -> bool {
    AUTO_TASKS.contains(&task_type)
}

fn is_enrollment_task_type(task_type: &str) -> bool {
    ENROLLMENT_TASKS.contains(&task_type)
}

fn task_kind(task_type: &str) -> Option<Kind> {
    match task_type {
        WATCH_VIDEO | WATCH_VIDEO_ON_MOBILE => Some(Kind::Watch),
        "PLAY_ON_DESKTOP" | "PLAY_ON_XBOX" | "PLAY_ON_PLAYSTATION" | "PLAY_ACTIVITY" => {
            Some(Kind::Play)
        }
        "ACHIEVEMENT_IN_ACTIVITY" => Some(Kind::Achievement),
        _ => None,
    }
}

fn find_task<'a>(quest: &'a Value, task_type: &str) -> Option<&'a Value> {
    let tasks = quest.pointer("/config/task_config_v2/tasks")?.as_object()?;

    if let Some(task) = tasks.get(task_type) {
        return Some(task);
    }

    tasks
        .values()
        .find(|task| task.get("type").and_then(Value::as_str) == Some(task_type))
}

fn task_types(quest: &Value) -> Vec<String> {
    let Some(tasks) = quest
        .pointer("/config/task_config_v2/tasks")
        .and_then(Value::as_object)
    else {
        return Vec::new();
    };

    tasks
        .iter()
        .map(|(name, task)| {
            task.get("type")
                .and_then(Value::as_str)
                .unwrap_or(name)
                .to_owned()
        })
        .collect()
}

fn join_operator(quest: &Value) -> Option<&str> {
    quest
        .pointer("/config/task_config_v2/join_operator")
        .and_then(Value::as_str)
}

fn enrollment_compatible(quest: &Value) -> bool {
    let tasks = task_types(quest);

    if tasks.is_empty() {
        return false;
    }

    let compatible = |task: &String| is_enrollment_task_type(task);

    if join_operator(quest) == Some("and") {
        tasks.iter().all(compatible)
    } else {
        tasks.iter().any(compatible)
    }
}

fn task_info(quest: &Value, task_type: &str) -> Option<TaskInfo> {
    let task = find_task(quest, task_type)?;
    let target = task
        .get("target")
        .and_then(Value::as_f64)
        .or_else(|| task.get("target").and_then(Value::as_u64).map(|v| v as f64))?;
    let application_id = task
        .pointer("/applications/0/id")
        .and_then(Snowflake::from_json);

    Some(TaskInfo {
        task_type: task_type.to_owned(),
        target,
        application_id,
    })
}

fn resolve_task(
    quest: &Value,
    settings: &CompletionSettings,
    enrolled: bool,
) -> Option<(TaskInfo, Kind)> {
    if !enrolled && !enrollment_compatible(quest) {
        return None;
    }

    let task_count = task_types(quest).len();

    if join_operator(quest) == Some("and") && task_count > 1 {
        return None;
    }

    for task_type in AUTO_TASKS {
        let Some(info) = task_info(quest, task_type) else {
            continue;
        };
        let Some(kind) = task_kind(task_type) else {
            continue;
        };

        if settings.task_enabled(quest, task_type) {
            return Some((info, kind));
        }
    }

    None
}

fn stored_progress(quest: &Value, task_type: &str, target: f64) -> Option<f64> {
    let wrapped = Quest(quest);

    if wrapped.status("completed_at").is_some() {
        return Some(target);
    }

    let progress = quest.pointer("/user_status/progress")?.as_object()?;
    let value = |task: &str| {
        progress
            .get(task)
            .and_then(|entry| entry.get("value"))
            .and_then(Value::as_f64)
    };

    if matches!(task_type, WATCH_VIDEO | WATCH_VIDEO_ON_MOBILE) {
        let desktop = value(WATCH_VIDEO);
        let mobile = value(WATCH_VIDEO_ON_MOBILE);

        return match (desktop, mobile) {
            (None, None) => None,
            _ => Some(desktop.unwrap_or(0.0).max(mobile.unwrap_or(0.0))),
        };
    }

    value(task_type)
}

fn normalize_quest_name(quest: &Value) -> String {
    let name = Quest(quest).name().trim().to_ascii_uppercase();

    if name.is_empty() {
        return "A".to_owned();
    }

    let base = name.strip_suffix("QUEST").map(str::trim).unwrap_or(&name);

    if base.is_empty() {
        "A".to_owned()
    } else {
        base.to_owned()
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

fn status_like(value: &Value) -> bool {
    let Some(object) = value.as_object() else {
        return false;
    };

    [
        "user_id",
        "quest_id",
        "enrolled_at",
        "completed_at",
        "claimed_at",
        "progress",
        "stream_progress_seconds",
        "claimed_tier",
        "dismissed_quest_content",
        "last_stream_heartbeat_at",
    ]
    .iter()
    .any(|key| object.contains_key(*key))
}

fn status_from_body(body: &Value) -> Option<Value> {
    for nested in ["user_status", "userStatus", "enrolled_quest_user_status"] {
        if let Some(status) = body.get(nested).filter(|value| value.is_object()) {
            return Some(status.clone());
        }
    }

    status_like(body).then(|| body.clone())
}

fn status_completed(status: &Value) -> bool {
    status
        .get("completed_at")
        .is_some_and(|value| !value.is_null())
}

fn status_progress(status: &Value, task_type: &str) -> Option<f64> {
    let progress = status.get("progress")?.as_object()?;
    let value = |task: &str| {
        progress
            .get(task)
            .and_then(|entry| entry.get("value"))
            .and_then(Value::as_f64)
    };

    if matches!(task_type, WATCH_VIDEO | WATCH_VIDEO_ON_MOBILE) {
        let desktop = value(WATCH_VIDEO);
        let mobile = value(WATCH_VIDEO_ON_MOBILE);

        return match (desktop, mobile) {
            (None, None) => None,
            _ => Some(desktop.unwrap_or(0.0).max(mobile.unwrap_or(0.0))),
        };
    }

    value(task_type)
}

fn grant_id_from_body(body: &Value, app_id: Snowflake) -> Result<Option<String>, ()> {
    let grants = body.as_array().ok_or(())?;
    let app_id = app_id.to_string();
    let mut found = None;

    for grant in grants {
        let id = grant
            .get("id")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
            .ok_or(())?;
        let application = grant
            .pointer("/application/id")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
            .ok_or(())?;

        if application == app_id {
            found = Some(id.to_owned());
        }
    }

    Ok(found)
}

fn auth_code_from_location(location: &str) -> Option<String> {
    let query = location.split_once('?')?.1;
    let query = query.split('#').next().unwrap_or(query);

    query
        .split('&')
        .filter_map(|pair| pair.split_once('=').or(Some((pair, ""))))
        .find(|(key, _)| percent_decode(key) == "code")
        .map(|(_, value)| percent_decode(value))
        .filter(|value| !value.is_empty())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Watch,
    Play,
    Achievement,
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

#[derive(Clone, Debug, PartialEq)]
struct TaskInfo {
    task_type: String,
    target: f64,
    application_id: Option<Snowflake>,
}

#[derive(Clone, Debug)]
struct Entry {
    task: TaskInfo,
    kind: Kind,
    source: Source,
    status: EntryStatus,
    progress: Option<f64>,
    waiting: bool,
    phase: Phase,
}

#[derive(Clone, Debug)]
enum Phase {
    Queued,
    Watch(Watch),
    Play(Play),
    Achievement(Achievement),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReportKind {
    Initial,
    Threshold,
    Final,
}

#[derive(Clone, Debug)]
struct WatchReport {
    kind: ReportKind,
    progress: f64,
    attempts_left: u32,
    retry_at: Option<Timestamp>,
    next_threshold_after: Option<f64>,
}

#[derive(Clone, Debug)]
enum WatchAction {
    Tick,
    Report(WatchReport),
}

#[derive(Clone, Debug)]
struct Watch {
    report_target: f64,
    completion_target: f64,
    displayed: f64,
    reported: f64,
    maximum_playback: f64,
    next_threshold: f64,
    has_reported_initial: bool,
    last_tick: Timestamp,
    speed_factor: f64,
    action: WatchAction,
}

#[derive(Clone, Debug)]
struct Play {
    target: f64,
    application_id: Option<Snowflake>,
    progress: f64,
    terminal: bool,
    attempts_left: u32,
    retry_at: Option<Timestamp>,
    next_beat_at: Option<Timestamp>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum AchievementStep {
    CheckGrant,
    Authorize,
    Ticket,
    DiscordSaysAuthorize,
    DiscordSaysProgress,
    CleanupCheckGrant,
    CleanupDelete { grant_id: String },
    Done,
}

#[derive(Clone, Debug)]
struct Achievement {
    app_id: Snowflake,
    had_grant: bool,
    auth_code: Option<String>,
    referrer: Option<String>,
    token: Option<String>,
    outcome: bool,
    step: AchievementStep,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ResumeRecord {
    timestamp: i64,
    quest_ids: Vec<Snowflake>,
    automatic_quest_ids: Vec<Snowflake>,
}

#[derive(Default)]
pub(super) struct CompletionState {
    settings: CompletionSettings,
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
}

impl CompletionState {
    pub(super) fn is_dirty(&self) -> bool {
        self.dirty
    }

    pub(super) fn clear_dirty(&mut self) {
        self.dirty = false;
    }

    pub(super) fn save_fields(&self) -> (Value, Value) {
        let resume: Map<String, Value> = self
            .resume
            .iter()
            .map(|(account, record)| {
                (
                    account.to_string(),
                    json!({
                        "timestamp": record.timestamp,
                        "quest_ids": record.quest_ids.iter().map(|id| id.to_string()).collect::<Vec<_>>(),
                        "automatic_quest_ids": record
                            .automatic_quest_ids
                            .iter()
                            .map(|id| id.to_string())
                            .collect::<Vec<_>>(),
                    }),
                )
            })
            .collect();
        let rate_limits: Map<String, Value> = self
            .rate_limits
            .iter()
            .map(|(account, until)| (account.to_string(), Value::from(until.unix_millis)))
            .collect();

        (Value::Object(resume), Value::Object(rate_limits))
    }

    pub(super) fn restore_fields(&mut self, saved: &Value) {
        self.resume = saved
            .get("resume")
            .and_then(Value::as_object)
            .into_iter()
            .flatten()
            .filter_map(|(account, record)| {
                let account = account.parse().ok()?;
                let timestamp = record.get("timestamp")?.as_i64()?;
                let quest_ids = record
                    .get("quest_ids")?
                    .as_array()?
                    .iter()
                    .filter_map(Snowflake::from_json)
                    .collect();
                let automatic_quest_ids = record
                    .get("automatic_quest_ids")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(Snowflake::from_json)
                    .collect();

                Some((
                    account,
                    ResumeRecord {
                        timestamp,
                        quest_ids,
                        automatic_quest_ids,
                    },
                ))
            })
            .collect();
        self.rate_limits = saved
            .get("rate_limits")
            .and_then(Value::as_object)
            .into_iter()
            .flatten()
            .filter_map(|(account, until)| {
                Some((
                    account.parse().ok()?,
                    Timestamp::from_unix_millis(until.as_i64()?),
                ))
            })
            .collect();
    }

    fn is_enrolled(&self, id: Snowflake, quest: &Quest<'_>) -> bool {
        quest.status("enrolled_at").is_some() || self.locally_enrolled.contains(&id)
    }

    fn resolve_for(&self, quest: &Value) -> Option<(TaskInfo, Kind)> {
        let wrapped = Quest(quest);
        let id = wrapped.id();
        let enrolled = id.is_some_and(|id| self.is_enrolled(id, &wrapped));

        resolve_task(quest, &self.settings, enrolled)
    }

    fn absorb_status(&mut self, id: Snowflake, status: &Value, now: Timestamp) -> Option<String> {
        let object = status.as_object()?;

        if object.is_empty() {
            return None;
        }

        let name = self
            .quests
            .get(&id)
            .map(normalize_quest_name)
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

        self.absorb_status(id, &status, now)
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

fn drive_watch(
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

fn drive_play(id: Snowflake, waiting: &mut bool, play: &mut Play, now: Timestamp) -> Step {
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

fn drive_achievement(
    id: Snowflake,
    target: f64,
    waiting: &mut bool,
    ach: &mut Achievement,
) -> Step {
    if *waiting {
        return Step::Idle;
    }

    let quest_id = id.to_string();
    let app_id = ach.app_id.to_string();
    let step = match &ach.step {
        AchievementStep::CheckGrant | AchievementStep::CleanupCheckGrant => {
            let suffix = if ach.step == AchievementStep::CheckGrant {
                "tokens"
            } else {
                "cleanup-tokens"
            };

            Fetch::discord(Method::GET, "/oauth2/tokens").tagged(format!("ach:{id}:{suffix}"))
        }
        AchievementStep::Authorize => {
            let scope = percent_encode("identify applications.entitlements");
            let route = format!(
                "/oauth2/authorize?client_id={app_id}&response_type=code&scope={scope}&state="
            );

            Fetch::discord(Method::POST, route)
                .json(json!({ "authorize": true }))
                .tagged(format!("ach:{id}:authorize"))
        }
        AchievementStep::Ticket => Fetch::discord(
            Method::POST,
            format!("/applications/{app_id}/proxy-tickets"),
        )
        .json(json!({}))
        .tagged(format!("ach:{id}:ticket")),
        AchievementStep::DiscordSaysAuthorize => {
            let Some(code) = ach.auth_code.as_deref() else {
                return Step::Finish(false);
            };
            let Some(referrer) = ach.referrer.as_deref() else {
                return Step::Finish(false);
            };

            Fetch::web(
                Method::POST,
                format!("https://{app_id}.discordsays.com/.proxy/acf/authorize"),
            )
            .json(json!({ "code": code }))
            .header("X-Auth-Token", "")
            .header("X-Discord-Quest-ID", quest_id)
            .header("Referer", referrer)
            .without_redirects()
            .tagged(format!("ach:{id}:dsauth"))
        }
        AchievementStep::DiscordSaysProgress => {
            let Some(token) = ach.token.as_deref() else {
                return Step::Finish(false);
            };
            let Some(referrer) = ach.referrer.as_deref() else {
                return Step::Finish(false);
            };
            Fetch::web(
                Method::POST,
                format!("https://{app_id}.discordsays.com/.proxy/acf/quest/progress"),
            )
            .json(json!({
                "progress": number_value(target),
                "quest_id": quest_id,
            }))
            .header("X-Auth-Token", token)
            .header("X-Discord-Quest-ID", quest_id)
            .header("Referer", referrer)
            .without_redirects()
            .tagged(format!("ach:{id}:dsprogress"))
        }
        AchievementStep::CleanupDelete { grant_id } => {
            Fetch::discord(Method::DELETE, format!("/oauth2/tokens/{grant_id}"))
                .tagged(format!("ach:{id}:cleanup-delete"))
        }
        AchievementStep::Done => return Step::Finish(ach.outcome),
    };

    *waiting = true;

    Step::Send(Box::new(step))
}

fn achievement_fail(ach: &mut Achievement) -> Option<bool> {
    ach.outcome = false;

    if ach.auth_code.is_some() && !ach.had_grant {
        ach.step = AchievementStep::CleanupCheckGrant;
        None
    } else {
        ach.step = AchievementStep::Done;
        Some(false)
    }
}

impl Questify {
    pub(super) fn configure_completion(&mut self, settings: &PluginSettings) {
        let next = CompletionSettings::parse(settings);
        let previous = &self.completion.settings;
        let was_enabled = previous.any_automation();
        let was_resume = previous.resume_interrupted;
        let was_stagger = previous.stagger_sequential;

        let changed_automation = *previous != next;
        let now_enabled = next.any_automation();

        if !next.any_automation() {
            self.completion.batch.clear();
            self.completion.next_batch_at = None;
        }

        if was_stagger && !next.stagger_sequential {
            self.completion.stagger_until = None;
        }

        let now_resume = next.resume_interrupted;

        self.completion.settings = next;

        if now_enabled && (!was_enabled || changed_automation) {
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

        self.completion.resolve_for(quest).is_none()
    }

    pub(super) fn inject_mobile_video_tasks(&self, listing: &mut Value) {
        let Some(quests) = listing.get_mut("quests").and_then(Value::as_array_mut) else {
            return;
        };

        for quest in quests {
            let inject = self.completion.settings.make_mobile_video_desktop
                || self.completion.settings.mobile_video_combo(quest);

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
        self.enqueue_batch(now);
    }

    fn restore_resume(&mut self, account: Snowflake, now: Timestamp) {
        let Some(record) = self.completion.resume.remove(&account) else {
            return;
        };

        self.completion.dirty = true;

        if !self.completion.settings.resume_interrupted
            || now.unix_millis - record.timestamp > RESUME_EXPIRY_MILLIS
        {
            return;
        }

        let automatic: BTreeSet<Snowflake> = record.automatic_quest_ids.iter().copied().collect();

        for id in record.quest_ids {
            if self.completion.entries.contains_key(&id) {
                continue;
            }

            let Some(quest) = self.completion.quests.get(&id).cloned() else {
                continue;
            };

            if self.listing_hides(&quest, now) || !self.completion_allowed(&quest, now) {
                continue;
            }

            let Some((task, kind)) = self.completion.resolve_for(&quest) else {
                continue;
            };
            let source = if automatic.contains(&id) {
                Source::Auto
            } else {
                Source::Resume
            };

            self.create_entry(&quest, id, task, kind, source, now);
        }

        self.sync_resume(now);
    }

    fn completion_allowed(&self, quest: &Value, now: Timestamp) -> bool {
        let wrapped = Quest(quest);

        if wrapped.is_claimed()
            || wrapped.status("completed_at").is_some()
            || wrapped.has_ended(now)
        {
            return false;
        }

        if let Some(starts) = Timestamp::parse_iso8601(wrapped.text("/config/starts_at"))
            && starts > now
        {
            return false;
        }

        true
    }

    fn batch_action(&self, id: Snowflake, quest: &Value, now: Timestamp) -> (bool, bool) {
        if !self.completion.settings.any_automation() {
            return (false, false);
        }

        if !self.completion_allowed(quest, now) || self.listing_hides(quest, now) {
            return (false, false);
        }

        let wrapped = Quest(quest);
        let enrolled = self.completion.is_enrolled(id, &wrapped);

        if !enrolled && !enrollment_compatible(quest) {
            return (false, false);
        }

        let existing = self.completion.entries.contains_key(&id);
        let complete = self.completion.settings.auto_complete
            && !existing
            && self.completion.resolve_for(quest).is_some();
        let enroll = !enrolled && (complete || self.completion.settings.auto_enroll);

        (enroll, complete)
    }

    fn enqueue_batch(&mut self, now: Timestamp) {
        if !self.completion.settings.any_automation() {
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

                let expiry = Timestamp::parse_iso8601(Quest(quest).text("/config/expires_at"))
                    .map(|at| at.unix_millis)
                    .unwrap_or(i64::MAX);

                Some((expiry, *id))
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

        let progress = stored_progress(quest, &task.task_type, task.target);

        self.completion.entries.insert(
            id,
            Entry {
                task,
                kind,
                source,
                status: EntryStatus::Queued,
                progress,
                waiting: false,
                phase: Phase::Queued,
            },
        );
        self.completion.queue.push_back(id);
        self.sync_resume(now);
        self.completion.dirty = true;
    }

    fn sync_resume(&mut self, now: Timestamp) {
        let Some(account) = self.completion.account else {
            return;
        };

        if !self.completion.settings.resume_interrupted || self.completion.entries.is_empty() {
            if self.completion.resume.remove(&account).is_some() {
                self.completion.dirty = true;
            }

            return;
        }

        let quest_ids: Vec<Snowflake> = self.completion.entries.keys().copied().collect();
        let automatic_quest_ids: Vec<Snowflake> = self
            .completion
            .entries
            .iter()
            .filter(|(_, entry)| entry.source == Source::Auto)
            .map(|(id, _)| *id)
            .collect();

        let record = ResumeRecord {
            timestamp: now.unix_millis,
            quest_ids,
            automatic_quest_ids,
        };

        if self.completion.resume.get(&account) != Some(&record) {
            self.completion.resume.insert(account, record);
            self.completion.dirty = true;
        }
    }

    pub(super) fn completion_wants_dispatch(&self, name: &str) -> bool {
        match name {
            "QUESTS_USER_STATUS_UPDATE" | "QUESTS_USER_COMPLETION_UPDATE" => true,
            "READY" => self.completion.settings.any_automation(),
            FETCH_TRIGGER => {
                self.completion.settings.any_automation() && self.completion.refresh_pending
            }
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
                if context.session.user_id.is_some() && self.completion.settings.any_automation() {
                    self.completion.refresh_pending = false;
                    self.last_fetch = Some(now);
                    background::queue(
                        &mut self.effects,
                        vec![Fetch::discord(Method::GET, QUEST_LISTING_ROUTE).tagged(FETCH_TAG)],
                    );
                }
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
            "QUESTS_USER_STATUS_UPDATE" | "QUESTS_USER_COMPLETION_UPDATE" => {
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

    fn enroll_on_fetch(&mut self, id: Snowflake, fetched: &Fetched, now: Timestamp) {
        if self.completion.batch_in_flight == Some(id) {
            self.completion.batch_in_flight = None;
        }

        if let Some(response) = fetched.response().filter(|response| response.is_success()) {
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

            if let Some(quest) = self.completion.quests.get(&id).cloned() {
                let (_, complete) = self.batch_action(id, &quest, now);

                if complete && let Some((task, kind)) = self.completion.resolve_for(&quest) {
                    self.create_entry(&quest, id, task, kind, Source::Auto, now);
                }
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

    fn watch_on_fetch(&mut self, id: Snowflake, fetched: &Fetched, now: Timestamp) {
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

    fn play_on_fetch(&mut self, id: Snowflake, fetched: &Fetched, now: Timestamp) {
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

    fn achievement_on_fetch(&mut self, id: Snowflake, fetched: &Fetched, now: Timestamp) {
        let success = fetched
            .response()
            .is_some_and(|response| response.is_success());
        let body = fetched
            .response()
            .filter(|response| response.is_success())
            .and_then(|response| response.json());
        let mut finish = None;

        let Some(entry) = self.completion.entries.get_mut(&id) else {
            return;
        };

        entry.waiting = false;

        let Entry { phase, .. } = entry;
        let Phase::Achievement(ach) = phase else {
            return;
        };

        match ach.step.clone() {
            AchievementStep::CheckGrant => {
                if success {
                    match body
                        .as_ref()
                        .map(|body| grant_id_from_body(body, ach.app_id))
                    {
                        Some(Ok(Some(grant))) => {
                            ach.had_grant = !grant.is_empty();
                            ach.step = AchievementStep::Authorize;
                        }
                        Some(Ok(None)) => {
                            ach.had_grant = false;
                            ach.step = AchievementStep::Authorize;
                        }
                        _ => {
                            ach.outcome = false;
                            ach.step = AchievementStep::Done;
                        }
                    }
                } else {
                    ach.outcome = false;
                    ach.step = AchievementStep::Done;
                }
            }
            AchievementStep::Authorize => {
                let code = success
                    .then(|| {
                        body.as_ref()
                            .and_then(|body| body.get("location"))
                            .and_then(Value::as_str)
                            .and_then(auth_code_from_location)
                    })
                    .flatten();

                if let Some(code) = code {
                    ach.auth_code = Some(code);
                    ach.step = AchievementStep::Ticket;
                } else {
                    ach.outcome = false;
                    ach.step = AchievementStep::Done;
                }
            }
            AchievementStep::Ticket => {
                let ticket = success
                    .then(|| {
                        body.as_ref()
                            .and_then(|body| body.get("ticket"))
                            .and_then(Value::as_str)
                            .filter(|ticket| !ticket.is_empty())
                    })
                    .flatten();

                if let Some(ticket) = ticket {
                    let referrer = format!(
                        "https://{}.discordsays.com/?instance_id=example-cl-instance&platform=desktop&discord_proxy_ticket={}",
                        ach.app_id,
                        percent_encode(ticket)
                    );

                    ach.referrer = Some(referrer);
                    ach.step = AchievementStep::DiscordSaysAuthorize;
                } else {
                    finish = achievement_fail(ach);
                }
            }
            AchievementStep::DiscordSaysAuthorize => {
                let token = success
                    .then(|| {
                        body.as_ref()
                            .and_then(|body| body.get("token"))
                            .and_then(Value::as_str)
                            .filter(|token| !token.is_empty())
                    })
                    .flatten();

                if let Some(token) = token {
                    ach.token = Some(token.to_owned());
                    ach.step = AchievementStep::DiscordSaysProgress;
                } else {
                    finish = achievement_fail(ach);
                }
            }
            AchievementStep::DiscordSaysProgress => {
                let ok = success
                    && body
                        .as_ref()
                        .and_then(|body| body.get("status"))
                        .and_then(Value::as_str)
                        == Some("ok");

                if ok {
                    ach.outcome = true;
                    ach.step = if ach.auth_code.is_some() && !ach.had_grant {
                        AchievementStep::CleanupCheckGrant
                    } else {
                        AchievementStep::Done
                    };

                    if ach.step == AchievementStep::Done {
                        finish = Some(true);
                    }
                } else {
                    finish = achievement_fail(ach);
                }
            }
            AchievementStep::CleanupCheckGrant => {
                let grant = success
                    .then(|| {
                        body.as_ref()
                            .and_then(|body| grant_id_from_body(body, ach.app_id).ok())
                            .flatten()
                    })
                    .flatten();

                if let Some(grant_id) = grant {
                    ach.step = AchievementStep::CleanupDelete { grant_id };
                } else {
                    ach.step = AchievementStep::Done;
                    finish = Some(ach.outcome);
                }
            }
            AchievementStep::CleanupDelete { .. } => {
                ach.step = AchievementStep::Done;
                finish = Some(ach.outcome);
            }
            AchievementStep::Done => {
                finish = Some(ach.outcome);
            }
        }

        if let Some(success) = finish {
            self.finish_entry(id, success, now);
        }
    }

    pub(super) fn advance_completion(&mut self, now: Timestamp) {
        let mut earliest: Option<Timestamp> = None;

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
                if complete && let Some((task, kind)) = self.completion.resolve_for(&quest) {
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
        let Some(quest) = self.completion.quests.get(&id) else {
            return false;
        };

        if !self.completion_allowed(quest, now) || self.listing_hides(quest, now) {
            return false;
        }

        self.completion.settings.task_enabled(quest, task_type)
            && resolve_task(
                quest,
                &self.completion.settings,
                self.completion.is_enrolled(id, &Quest(quest)),
            )
            .is_some_and(|(task, _)| task.task_type == task_type)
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

        if let Some(entry) = self.completion.entries.get_mut(&id) {
            entry.status = EntryStatus::Running;
            entry.phase = phase;
            entry.progress = progress;
            entry.waiting = false;
        }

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
        let stored = stored_progress(quest, &entry.task.task_type, target)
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

    fn finish_entry(&mut self, id: Snowflake, _success: bool, now: Timestamp) {
        let removed = self.completion.entries.remove(&id);

        self.completion.queue.retain(|queued| *queued != id);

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
