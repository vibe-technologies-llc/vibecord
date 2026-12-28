use std::collections::{BTreeSet, HashSet};

use vibecord_plugin_api::{PluginSettings, Snowflake, Timestamp};

use super::{
    model::{Quest, TaskGroup, task_type},
    settings::{
        HIDDEN_REWARDS, HIDDEN_TASKS, HIDDEN_TERMS, HIDE_CLAIMED, HIDE_EXPIRED, IGNORED_QUESTS,
        NOTICE_REWARDS, NOTICE_TASKS, REWARD_OPTIONS, REWARD_TYPES, TASK_GROUP_OPTIONS,
    },
};
use crate::terms;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TermField {
    Any,
    Name,
    Game,
    Publisher,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Term {
    pub(super) field: TermField,
    pub(super) value: String,
}

impl Term {
    pub(super) fn parse_all(raw: &str) -> Vec<Self> {
        raw.split(',')
            .map(|entry| entry.trim().to_lowercase())
            .filter(|entry| !entry.is_empty())
            .map(|entry| Self::parse(&entry))
            .filter(|term| !term.value.is_empty())
            .collect()
    }

    pub(super) fn parse(entry: &str) -> Self {
        let prefixed = entry.split_once(':').and_then(|(prefix, value)| {
            let field = match prefix.trim() {
                "name" | "quest" => TermField::Name,
                "game" | "title" => TermField::Game,
                "pub" | "publisher" => TermField::Publisher,
                _ => return None,
            };

            Some(Self {
                field,
                value: value.trim().to_owned(),
            })
        });

        prefixed.unwrap_or_else(|| Self {
            field: TermField::Any,
            value: entry.to_owned(),
        })
    }

    pub(super) fn matches(&self, quest: &Quest<'_>) -> bool {
        let contains = |text: &str| text.to_lowercase().contains(&self.value);

        match self.field {
            TermField::Any => {
                contains(quest.name()) || contains(quest.game()) || contains(quest.publisher())
            }

            TermField::Name => contains(quest.name()),
            TermField::Game => contains(quest.game()),
            TermField::Publisher => contains(quest.publisher()),
        }
    }
}

#[derive(Clone, Debug, Default)]
pub(super) struct Filters {
    pub(super) claimed: bool,
    pub(super) expired: bool,
    pub(super) rewards: BTreeSet<u64>,
    pub(super) groups: Vec<TaskGroup>,
    pub(super) terms: Vec<Term>,
    ignored: HashSet<Snowflake>,
    notice_rewards: BTreeSet<u64>,
    notice_groups: Vec<TaskGroup>,
}

impl Filters {
    pub(super) fn from_settings(settings: &PluginSettings) -> Self {
        let rewards = REWARD_OPTIONS
            .iter()
            .zip(REWARD_TYPES)
            .filter(|((value, _), _)| settings.contains(HIDDEN_REWARDS, value))
            .map(|(_, reward)| reward)
            .collect();
        let groups = TASK_GROUP_OPTIONS
            .iter()
            .zip(TaskGroup::ALL)
            .filter(|((value, _), _)| settings.contains(HIDDEN_TASKS, value))
            .map(|(_, group)| group)
            .collect();

        let notice_rewards = REWARD_OPTIONS
            .iter()
            .zip(REWARD_TYPES)
            .filter(|((value, _), _)| !settings.contains(NOTICE_REWARDS, value))
            .map(|(_, reward)| reward)
            .collect();
        let notice_groups = TASK_GROUP_OPTIONS
            .iter()
            .zip(TaskGroup::ALL)
            .filter(|((value, _), _)| !settings.contains(NOTICE_TASKS, value))
            .map(|(_, group)| group)
            .collect();

        Self {
            ignored: terms::ids(settings.text(IGNORED_QUESTS)),
            notice_rewards,
            notice_groups,
            claimed: settings.bool(HIDE_CLAIMED),
            expired: settings.bool(HIDE_EXPIRED),
            rewards,
            groups,
            terms: Term::parse_all(settings.text(HIDDEN_TERMS)),
        }
    }

    pub(super) fn hides_task(&self, name: &str) -> bool {
        task_type(name).is_some_and(|task| self.groups.contains(&task.group))
    }

    pub(super) fn keeps_from_automation(&self, quest: &Quest<'_>) -> bool {
        self.ignores(quest)
            || (self.claimed && quest.is_claimed())
            || self.hides_by_relevance(quest)
    }

    pub(super) fn ignores(&self, quest: &Quest<'_>) -> bool {
        quest.id().is_some_and(|id| self.ignored.contains(&id))
    }

    pub(super) fn keeps_from_notices(&self, quest: &Quest<'_>) -> bool {
        let notices = Self {
            rewards: self.notice_rewards.clone(),
            groups: self.notice_groups.clone(),
            ..Self::default()
        };

        self.ignores(quest) || notices.hides_by_relevance(quest)
    }

    pub(super) fn hides(&self, quest: &Quest<'_>, now: Timestamp) -> bool {
        if self.ignores(quest) || (self.claimed && quest.is_claimed()) {
            return true;
        }

        if self.expired && quest.has_ended(now) {
            return true;
        }

        !quest.has_progress() && self.hides_by_relevance(quest)
    }

    pub(super) fn hides_by_relevance(&self, quest: &Quest<'_>) -> bool {
        let rewards = quest.reward_types();
        let tasks = quest.task_types();

        let hidden_rewards =
            !rewards.is_empty() && rewards.iter().all(|reward| self.rewards.contains(reward));
        let hidden_tasks = !tasks.is_empty()
            && if quest.needs_every_task() {
                tasks.iter().any(|task| self.hides_task(task))
            } else {
                tasks.iter().all(|task| self.hides_task(task))
            };

        hidden_rewards || hidden_tasks || self.terms.iter().any(|term| term.matches(quest))
    }
}
