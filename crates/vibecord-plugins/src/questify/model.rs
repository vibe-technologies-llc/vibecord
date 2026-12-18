use serde_json::Value;
use vibecord_plugin_api::{Notice, Snowflake, Timestamp};

pub(super) const REWARD_CODE: u64 = 1;
pub(super) const IN_GAME: u64 = 2;
pub(super) const COLLECTIBLE: u64 = 3;
pub(super) const ORBS: u64 = 4;
pub(super) const NITRO: u64 = 5;

pub(super) const WATCH_VIDEO: &str = "WATCH_VIDEO";
pub(super) const WATCH_VIDEO_ON_MOBILE: &str = "WATCH_VIDEO_ON_MOBILE";

const STATUS_KEYS: [&str; 10] = [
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
];
const NESTED_STATUS_KEYS: [&str; 3] = ["user_status", "userStatus", "enrolled_quest_user_status"];
const FALLBACK_NAME: &str = "A";
const QUEST_SUFFIX: &str = "QUEST";
const UNNAMED_QUEST: &str = "An unnamed quest";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Kind {
    Watch,
    Play,
    Achievement,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TaskGroup {
    Video,
    Play,
    Stream,
    Achievement,
}

impl TaskGroup {
    pub(super) const ALL: [Self; 4] = [Self::Video, Self::Play, Self::Stream, Self::Achievement];
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Console {
    PlayStation,
    Xbox,
}

impl Console {
    pub(super) fn from_connection(kind: &str) -> Option<Self> {
        match kind {
            "playstation" => Some(Self::PlayStation),
            "xbox" => Some(Self::Xbox),
            _ => None,
        }
    }
}

#[derive(Debug)]
pub(super) struct TaskType {
    pub(super) name: &'static str,
    pub(super) group: TaskGroup,
    pub(super) completes_as: Option<Kind>,
    pub(super) enrols: bool,
    pub(super) console: Option<Console>,
}

impl TaskType {
    const fn new(
        name: &'static str,
        group: TaskGroup,
        completes_as: Option<Kind>,
        enrols: bool,
    ) -> Self {
        Self {
            name,
            group,
            completes_as,
            enrols,
            console: None,
        }
    }

    const fn console(name: &'static str, console: Console) -> Self {
        Self {
            name,
            group: TaskGroup::Play,
            completes_as: Some(Kind::Play),
            enrols: true,
            console: Some(console),
        }
    }
}

pub(super) const TASK_TYPES: [TaskType; 10] = [
    TaskType::new(WATCH_VIDEO, TaskGroup::Video, Some(Kind::Watch), true),
    TaskType::new(
        WATCH_VIDEO_ON_MOBILE,
        TaskGroup::Video,
        Some(Kind::Watch),
        true,
    ),
    TaskType::new(
        "ACHIEVEMENT_IN_ACTIVITY",
        TaskGroup::Achievement,
        Some(Kind::Achievement),
        true,
    ),
    TaskType::new("PLAY_ACTIVITY", TaskGroup::Play, Some(Kind::Play), true),
    TaskType::new("PLAY_ON_DESKTOP", TaskGroup::Play, Some(Kind::Play), true),
    TaskType::console("PLAY_ON_PLAYSTATION", Console::PlayStation),
    TaskType::console("PLAY_ON_XBOX", Console::Xbox),
    TaskType::new("ACHIEVEMENT_IN_GAME", TaskGroup::Achievement, None, true),
    TaskType::new("PLAY_ON_DESKTOP_V2", TaskGroup::Play, None, false),
    TaskType::new("STREAM_ON_DESKTOP", TaskGroup::Stream, None, false),
];

pub(super) fn task_type(name: &str) -> Option<&'static TaskType> {
    TASK_TYPES.iter().find(|task| task.name == name)
}

pub(super) fn completable_tasks() -> impl Iterator<Item = &'static TaskType> {
    TASK_TYPES.iter().filter(|task| task.completes_as.is_some())
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct TaskInfo {
    pub(super) task_type: String,
    pub(super) target: f64,
    pub(super) application_id: Option<Snowflake>,
}

pub(super) fn status_like(value: &Value) -> bool {
    value
        .as_object()
        .is_some_and(|object| STATUS_KEYS.iter().any(|key| object.contains_key(*key)))
}

pub(super) fn status_from_body(body: &Value) -> Option<Value> {
    NESTED_STATUS_KEYS
        .iter()
        .find_map(|nested| body.get(*nested).filter(|value| value.is_object()))
        .cloned()
        .or_else(|| status_like(body).then(|| body.clone()))
}

pub(super) fn status_completed(status: &Value) -> bool {
    status
        .get("completed_at")
        .is_some_and(|value| !value.is_null())
}

pub(super) fn status_progress(status: &Value, task_type: &str) -> Option<f64> {
    let progress = status.get("progress")?.as_object()?;
    let value = |task: &str| {
        progress
            .get(task)
            .and_then(|entry| entry.get("value"))
            .and_then(Value::as_f64)
    };

    if task_type_group(task_type) == Some(TaskGroup::Video) {
        let desktop = value(WATCH_VIDEO);
        let mobile = value(WATCH_VIDEO_ON_MOBILE);

        return match (desktop, mobile) {
            (None, None) => None,
            _ => Some(desktop.unwrap_or(0.0).max(mobile.unwrap_or(0.0))),
        };
    }

    value(task_type)
}

fn task_type_group(name: &str) -> Option<TaskGroup> {
    task_type(name).map(|task| task.group)
}

pub(super) struct Quest<'a>(pub(super) &'a Value);

impl Quest<'_> {
    pub(super) fn id(&self) -> Option<Snowflake> {
        Snowflake::field(self.0, "id")
    }

    pub(super) fn text(&self, pointer: &str) -> &str {
        self.0
            .pointer(pointer)
            .and_then(Value::as_str)
            .unwrap_or_default()
    }

    pub(super) fn name(&self) -> &str {
        self.text("/config/messages/quest_name")
    }

    pub(super) fn game(&self) -> &str {
        self.text("/config/messages/game_title")
    }

    pub(super) fn publisher(&self) -> &str {
        self.text("/config/messages/game_publisher")
    }

    pub(super) fn display_name(&self) -> &str {
        [self.name(), self.game()]
            .into_iter()
            .map(str::trim)
            .find(|text| !text.is_empty())
            .unwrap_or(UNNAMED_QUEST)
    }

    pub(super) fn short_name(&self) -> String {
        let name = self.name().trim().to_ascii_uppercase();
        let base = name
            .strip_suffix(QUEST_SUFFIX)
            .map_or(name.as_str(), str::trim);

        if base.is_empty() {
            FALLBACK_NAME.to_owned()
        } else {
            base.to_owned()
        }
    }

    fn rewards(&self) -> impl Iterator<Item = &Value> {
        self.0
            .pointer("/config/rewards_config/rewards")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
    }

    pub(super) fn reward_types(&self) -> Vec<u64> {
        self.rewards()
            .filter_map(|reward| reward.get("type").and_then(Value::as_u64))
            .collect()
    }

    fn reward_names(&self) -> Vec<&str> {
        self.rewards()
            .filter_map(|reward| reward.pointer("/messages/name").and_then(Value::as_str))
            .collect()
    }

    fn task_config(&self) -> Option<&Value> {
        self.0
            .pointer("/config/task_config_v2")
            .or_else(|| self.0.pointer("/config/task_config"))
            .filter(|config| !config.is_null())
    }

    fn tasks(&self) -> impl Iterator<Item = (&str, &Value)> {
        self.task_config()
            .and_then(|config| config.get("tasks"))
            .and_then(Value::as_object)
            .into_iter()
            .flatten()
            .map(|(name, task)| {
                let kind = task.get("type").and_then(Value::as_str).unwrap_or(name);

                (kind, task)
            })
    }

    pub(super) fn task_types(&self) -> Vec<&str> {
        self.tasks().map(|(kind, _)| kind).collect()
    }

    pub(super) fn needs_every_task(&self) -> bool {
        self.task_config()
            .and_then(|config| config.get("join_operator"))
            .and_then(Value::as_str)
            == Some("and")
    }

    pub(super) fn needs_console(&self) -> bool {
        self.task_types()
            .into_iter()
            .filter_map(task_type)
            .any(|task| task.console.is_some())
    }

    pub(super) fn enrolment_compatible(&self, runs: impl Fn(&str) -> bool) -> bool {
        let tasks = self.task_types();
        let enrols = |task: &&str| task_type(task).is_some_and(|known| known.enrols) && runs(task);

        match (tasks.is_empty(), self.needs_every_task()) {
            (true, _) => false,
            (false, true) => tasks.iter().all(enrols),
            (false, false) => tasks.iter().any(enrols),
        }
    }

    pub(super) fn task_info(&self, task_type: &str) -> Option<TaskInfo> {
        let (_, task) = self.tasks().find(|(kind, _)| *kind == task_type)?;
        let target = task.get("target").and_then(Value::as_f64)?;
        let application_id = task
            .pointer("/applications/0/id")
            .and_then(Snowflake::from_json);

        Some(TaskInfo {
            task_type: task_type.to_owned(),
            target,
            application_id,
        })
    }

    pub(super) fn stored_progress(&self, task_type: &str, target: f64) -> Option<f64> {
        if self.is_completed() {
            return Some(target);
        }

        status_progress(self.0.get("user_status")?, task_type)
    }

    pub(super) fn status(&self, key: &str) -> Option<&Value> {
        self.0
            .get("user_status")
            .and_then(|status| status.get(key))
            .filter(|value| !value.is_null())
    }

    pub(super) fn is_enrolled(&self) -> bool {
        self.status("enrolled_at").is_some()
    }

    pub(super) fn is_claimed(&self) -> bool {
        self.status("claimed_at").is_some()
    }

    pub(super) fn is_completed(&self) -> bool {
        self.status("completed_at").is_some()
    }

    pub(super) fn has_ended(&self, now: Timestamp) -> bool {
        Timestamp::parse_iso8601(self.text("/config/expires_at")).is_some_and(|end| end <= now)
    }

    pub(super) fn has_started(&self, now: Timestamp) -> bool {
        Timestamp::parse_iso8601(self.text("/config/starts_at")).is_none_or(|start| start <= now)
    }

    pub(super) fn expires_at(&self) -> i64 {
        Timestamp::parse_iso8601(self.text("/config/expires_at"))
            .map_or(i64::MAX, |at| at.unix_millis)
    }

    pub(super) fn has_progress(&self) -> bool {
        let finished = self.is_completed() || self.is_claimed();
        let streamed = self
            .status("stream_progress_seconds")
            .and_then(Value::as_f64)
            .is_some_and(|seconds| seconds > 0.0);
        let progressed = self
            .status("progress")
            .and_then(Value::as_object)
            .into_iter()
            .flatten()
            .any(|(_, task)| {
                task.get("value")
                    .and_then(Value::as_f64)
                    .is_some_and(|value| value > 0.0)
                    || task.get("completed_at").is_some_and(|at| !at.is_null())
            });

        finished || streamed || progressed
    }

    pub(super) fn notice(&self) -> Notice {
        let name = [self.name(), self.game()]
            .into_iter()
            .find(|text| !text.is_empty())
            .unwrap_or("A new quest");
        let rewards = self.reward_names();

        let body = if rewards.is_empty() {
            name.to_owned()
        } else {
            format!("{name}: {}", rewards.join(", "))
        };

        Notice::new("New quest", body)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn the_older_task_config_is_read_when_the_newer_is_missing() {
        let quest = json!({
            "config": {
                "task_config": {
                    "join_operator": "or",
                    "tasks": { "PLAY_ON_DESKTOP": { "type": "PLAY_ON_DESKTOP", "target": 900 } }
                }
            }
        });

        let quest = Quest(&quest);

        assert_eq!(quest.task_types(), ["PLAY_ON_DESKTOP"]);
        assert!(quest.enrolment_compatible(|_| true));
        assert!(!quest.enrolment_compatible(|_| false));
        assert_eq!(
            quest.task_info("PLAY_ON_DESKTOP").map(|task| task.target),
            Some(900.0)
        );
    }

    #[test]
    fn a_quest_needing_a_task_that_cannot_enrol_is_not_enrolled() {
        let quest = json!({
            "config": {
                "task_config_v2": {
                    "join_operator": "and",
                    "tasks": {
                        "WATCH_VIDEO": { "target": 30 },
                        "STREAM_ON_DESKTOP": { "target": 900 }
                    }
                }
            }
        });

        assert!(!Quest(&quest).enrolment_compatible(|_| true));
    }

    #[test]
    fn video_progress_takes_the_further_of_desktop_and_mobile() {
        let status = json!({
            "progress": {
                "WATCH_VIDEO": { "value": 4 },
                "WATCH_VIDEO_ON_MOBILE": { "value": 9 }
            }
        });

        assert_eq!(status_progress(&status, WATCH_VIDEO), Some(9.0));
        assert_eq!(status_progress(&status, "PLAY_ON_DESKTOP"), None);
    }

    #[test]
    fn the_short_name_drops_the_quest_suffix() {
        let named = |name: &str| json!({ "config": { "messages": { "quest_name": name } } });

        assert_eq!(
            Quest(&named("Marvel Rivals Quest")).short_name(),
            "MARVEL RIVALS"
        );
        assert_eq!(Quest(&named("Quest")).short_name(), "A");
    }
}
