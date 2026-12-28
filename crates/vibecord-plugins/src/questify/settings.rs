use std::collections::BTreeSet;

use vibecord_plugin_api::{
    ChatCommand, Condition, Options, PluginMeta, PluginSettings, SettingSpec,
};

use super::model::{
    COLLECTIBLE, IN_GAME, NITRO, ORBS, Quest, REWARD_CODE, WATCH_VIDEO_ON_MOBILE, completable_tasks,
};

pub(super) const HIDE_PROMOS: &str = "hide_promos";
pub(super) const HIDE_CLAIMED: &str = "hide_claimed";
pub(super) const HIDE_EXPIRED: &str = "hide_expired";
pub(super) const HIDDEN_REWARDS: &str = "hidden_rewards";
pub(super) const HIDDEN_TASKS: &str = "hidden_tasks";
pub(super) const HIDDEN_TERMS: &str = "hidden_terms";
pub(super) const NOTIFY_NEW: &str = "notify_new";
pub(super) const NOTIFY_HIDDEN: &str = "notify_hidden";
pub(super) const FETCH_MINUTES: &str = "fetch_minutes";
pub(super) const TIMER_MINUTES: &str = "timer_minutes";
pub(super) const NOTICE_REWARDS: &str = "notice_rewards";
pub(super) const NOTICE_TASKS: &str = "notice_tasks";
pub(super) const IGNORED_QUESTS: &str = "ignored_quests";
pub(super) const HIDE_PROFILE_BADGE: &str = "hide_profile_badge";
pub(super) const AUTO_ENROLL: &str = "auto_enroll_quests";
pub(super) const AUTO_COMPLETE: &str = "auto_complete_quests";
pub(super) const AUTO_COMPLETE_REWARDS: &str = "auto_complete_rewards";
pub(super) const AUTO_COMPLETE_TASKS: &str = "auto_complete_tasks";
pub(super) const COMPLETE_VIDEO_QUICKER: &str = "complete_video_quests_quicker";
pub(super) const MAKE_MOBILE_VIDEO_DESKTOP: &str = "make_mobile_video_quests_desktop_compatible";
pub(super) const STAGGER_SEQUENTIAL: &str = "stagger_sequential_auto_completes";
pub(super) const SIMULTANEOUS_COMPLETE: &str = "auto_complete_quests_simultaneously";
pub(super) const RESUME_INTERRUPTED: &str = "resume_interrupted_quests";
pub(super) const HIDE_NON_AUTO_COMPLETABLE: &str = "hide_non_auto_completable_quests";
pub(super) const NOTIFY_COMPLETE: &str = "notify_quest_complete";
pub(super) const NOTIFY_PROGRESS: &str = "notify_quest_progress";

pub(super) const STATUS_COMMAND: &str = "quests";

pub(super) const REWARD_OPTIONS: Options = &[
    ("orbs", "Orbs"),
    ("nitro", "Nitro"),
    ("codes", "Reward codes"),
    ("in-game", "In-game items"),
    ("collectibles", "Profile collectibles"),
];
pub(super) const REWARD_TYPES: [u64; 5] = [ORBS, NITRO, REWARD_CODE, IN_GAME, COLLECTIBLE];
pub(super) const EVERY_REWARD: &[&str] = &["orbs", "nitro", "codes", "in-game", "collectibles"];

pub(super) const TASK_GROUP_OPTIONS: Options = &[
    ("video", "Watching a video"),
    ("play", "Playing"),
    ("stream", "Streaming"),
    ("achievement", "Reaching an achievement"),
];

pub(super) const EVERY_TASK_GROUP: &[&str] = &["video", "play", "stream", "achievement"];

pub(super) const AUTO_TASK_OPTIONS: Options = &[
    ("watch-video", "Watch video"),
    ("watch-video-on-mobile", "Watch video on mobile"),
    ("achievement-in-activity", "Achievement in activity"),
    ("play-activity", "Play activity"),
    ("play-on-desktop", "Play on desktop"),
    ("play-on-playstation", "Play on PlayStation"),
    ("play-on-xbox", "Play on Xbox"),
];
pub(super) const EVERY_AUTO_TASK: &[&str] = &[
    "watch-video",
    "watch-video-on-mobile",
    "achievement-in-activity",
    "play-activity",
    "play-on-desktop",
    "play-on-playstation",
    "play-on-xbox",
];

pub(super) const WITH_AUTO_COMPLETE: &[Condition] = &[Condition::On(AUTO_COMPLETE)];

pub(super) static META: PluginMeta = PluginMeta {
    id: "questify",
    name: "Questify",
    description: "Hides sponsored quest promos and the quests you do not care about (by reward, task, status or name), tells you when new quests arrive, and can enrol in and auto-complete compatible quests (/quests shows what it is doing). Auto-completing reports quest progress that did not happen, which Discord's platform manipulation policy forbids and can restrict quests or the account. Hide Quests, when on, hides every quest first.",
    authors: &["vibecord", "Equicord"],
    enabled_by_default: false,
    required: false,
    settings: &[
        SettingSpec::bool(
            HIDE_PROMOS,
            "Keep sponsored quest promos away by answering Discord's placement request with none. The Quests page still lists every quest.",
            true,
        ),
        SettingSpec::bool(
            HIDE_CLAIMED,
            "Hide quests whose reward you already claimed.",
            false,
        ),
        SettingSpec::bool(HIDE_EXPIRED, "Hide quests that have ended.", false),
        SettingSpec::list(
            HIDDEN_REWARDS,
            "Hide quests whose every reward is one of these. Quests you already made progress on stay listed, but are never enrolled in or auto-completed.",
            &[],
            REWARD_OPTIONS,
        ),
        SettingSpec::list(
            HIDDEN_TASKS,
            "Hide quests done this way (for a quest with several tasks: all of them, or any when it needs every task). Auto-completion never runs a hidden task.",
            &[],
            TASK_GROUP_OPTIONS,
        ),
        SettingSpec::text(
            HIDDEN_TERMS,
            "Hide quests whose name, game or publisher contains one of these comma-separated terms. Prefix a term with name:, game: or publisher: to look at that field only.",
            "",
        ),
        SettingSpec::bool(
            NOTIFY_NEW,
            "Show a desktop notification when a new quest arrives.",
            true,
        ),
        SettingSpec::bool(
            NOTIFY_HIDDEN,
            "Also tell about new quests the settings above hide.",
            false,
        )
        .requires(&[Condition::On(NOTIFY_NEW)]),
        SettingSpec::list(
            NOTICE_REWARDS,
            "Tell about new quests with one of these rewards.",
            EVERY_REWARD,
            REWARD_OPTIONS,
        )
        .requires(&[Condition::On(NOTIFY_NEW)]),
        SettingSpec::list(
            NOTICE_TASKS,
            "Tell about new quests done one of these ways.",
            EVERY_TASK_GROUP,
            TASK_GROUP_OPTIONS,
        )
        .requires(&[Condition::On(NOTIFY_NEW)]),
        SettingSpec::text(
            IGNORED_QUESTS,
            "Ids of quests to ignore, separated by commas: they are not listed, told about or auto-completed.",
            "",
        ),
        SettingSpec::bool(
            HIDE_PROFILE_BADGE,
            "Remove the quest badge from profiles.",
            false,
        ),
        SettingSpec::integer(
            TIMER_MINUTES,
            "Look for new quests every this many minutes on a timer instead of as messages arrive (0 uses the setting below).",
            0,
            0,
            1440,
        ),
        SettingSpec::integer(
            FETCH_MINUTES,
            "Look for new quests every this many minutes while messages arrive (0 looks only when Discord does).",
            45,
            0,
            1440,
        ),
        SettingSpec::bool(
            AUTO_ENROLL,
            "Accept eligible quests by yourself, console quests only with that console's account linked; while auto-completion is on, only the quests it would complete. Without it, auto-completion only works on quests you accepted.",
            false,
        ),
        SettingSpec::bool(
            AUTO_COMPLETE,
            "Auto-complete accepted quests whose reward and task are ticked below. Reports progress that did not happen, against Discord's platform manipulation policy.",
            false,
        ),
        SettingSpec::list(
            AUTO_COMPLETE_REWARDS,
            "Auto-complete quests with one of these rewards.",
            EVERY_REWARD,
            REWARD_OPTIONS,
        )
        .requires(WITH_AUTO_COMPLETE),
        SettingSpec::list(
            AUTO_COMPLETE_TASKS,
            "Auto-complete quests done with one of these tasks. PlayStation and Xbox tasks are started only while that account is linked to Discord.",
            EVERY_AUTO_TASK,
            AUTO_TASK_OPTIONS,
        )
        .requires(WITH_AUTO_COMPLETE),
        SettingSpec::bool(
            COMPLETE_VIDEO_QUICKER,
            "Use Discord's 24-second video leeway and time elapsed since enrolment when auto-completing video quests.",
            false,
        )
        .requires(WITH_AUTO_COMPLETE),
        SettingSpec::bool(
            MAKE_MOBILE_VIDEO_DESKTOP,
            "Offer mobile-only video quests a desktop video task.",
            false,
        ),
        SettingSpec::bool(
            SIMULTANEOUS_COMPLETE,
            "Auto-complete queued quests at the same time instead of one after another.",
            false,
        )
        .requires(WITH_AUTO_COMPLETE),
        SettingSpec::bool(
            STAGGER_SEQUENTIAL,
            "Wait a random 5 seconds to 3 minutes between quests auto-completed one after another.",
            true,
        )
        .requires(&[
            Condition::On(AUTO_COMPLETE),
            Condition::Off(SIMULTANEOUS_COMPLETE),
        ]),
        SettingSpec::bool(
            RESUME_INTERRUPTED,
            "Resume interrupted auto-completions for an hour after a restart or reload.",
            false,
        )
        .requires(WITH_AUTO_COMPLETE),
        SettingSpec::bool(
            HIDE_NON_AUTO_COMPLETABLE,
            "Hide unfinished, unclaimed quests that auto-completion would not take.",
            false,
        )
        .requires(WITH_AUTO_COMPLETE),
        SettingSpec::bool(
            NOTIFY_COMPLETE,
            "Show a desktop notification when a quest completes.",
            true,
        ),
        SettingSpec::bool(
            NOTIFY_PROGRESS,
            "Show a desktop notification when Questify accepts a quest, starts auto-completing one, or has to give one up. /quests lists what it is doing.",
            true,
        ),
    ],
    message_commands: &[],
    chat_commands: &[ChatCommand {
        name: STATUS_COMMAND,
        description: "Show which quests Questify is accepting and auto-completing, and how far each is",
        options: &[],
    }],
};

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Automation {
    pub(super) enrol: bool,
    pub(super) complete: bool,
    rewards: BTreeSet<u64>,
    tasks: BTreeSet<&'static str>,
    pub(super) complete_video_quicker: bool,
    pub(super) make_mobile_video_desktop: bool,
    pub(super) stagger_sequential: bool,
    pub(super) simultaneous: bool,
    pub(super) resume_interrupted: bool,
    pub(super) hide_non_auto_completable: bool,
    pub(super) notify_complete: bool,
    pub(super) notify_progress: bool,
}

impl Default for Automation {
    fn default() -> Self {
        Self::from_settings(&PluginSettings::defaults(META.settings))
    }
}

impl Automation {
    pub(super) fn from_settings(settings: &PluginSettings) -> Self {
        let rewards = REWARD_OPTIONS
            .iter()
            .zip(REWARD_TYPES)
            .filter(|((value, _), _)| settings.contains(AUTO_COMPLETE_REWARDS, value))
            .map(|(_, reward)| reward)
            .collect();
        let tasks = AUTO_TASK_OPTIONS
            .iter()
            .zip(completable_tasks())
            .filter(|((value, _), _)| settings.contains(AUTO_COMPLETE_TASKS, value))
            .map(|(_, task)| task.name)
            .collect();

        Self {
            enrol: settings.bool(AUTO_ENROLL),
            complete: settings.bool(AUTO_COMPLETE),
            rewards,
            tasks,
            complete_video_quicker: settings.bool(COMPLETE_VIDEO_QUICKER),
            make_mobile_video_desktop: settings.bool(MAKE_MOBILE_VIDEO_DESKTOP),
            stagger_sequential: settings.bool(STAGGER_SEQUENTIAL),
            simultaneous: settings.bool(SIMULTANEOUS_COMPLETE),
            resume_interrupted: settings.bool(RESUME_INTERRUPTED),
            hide_non_auto_completable: settings.bool(HIDE_NON_AUTO_COMPLETABLE),
            notify_complete: settings.bool(NOTIFY_COMPLETE),
            notify_progress: settings.bool(NOTIFY_PROGRESS),
        }
    }

    pub(super) fn any(&self) -> bool {
        self.enrol || self.complete
    }

    pub(super) fn completes(&self, quest: &Quest<'_>, task_type: &str) -> bool {
        self.complete
            && self.tasks.contains(task_type)
            && quest
                .reward_types()
                .iter()
                .any(|reward| self.rewards.contains(reward))
    }

    pub(super) fn offers_desktop_video(&self, quest: &Quest<'_>) -> bool {
        self.make_mobile_video_desktop || self.completes(quest, WATCH_VIDEO_ON_MOBILE)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::questify::model::{TaskGroup, WATCH_VIDEO};

    fn values(options: Options) -> Vec<&'static str> {
        options.iter().map(|(value, _)| *value).collect()
    }

    #[test]
    fn option_tables_follow_the_model() {
        let kebab = |name: &str| name.to_ascii_lowercase().replace('_', "-");

        assert_eq!(
            values(AUTO_TASK_OPTIONS),
            completable_tasks()
                .map(|task| kebab(task.name))
                .collect::<Vec<_>>()
        );
        assert_eq!(TASK_GROUP_OPTIONS.len(), TaskGroup::ALL.len());
        assert_eq!(REWARD_OPTIONS.len(), REWARD_TYPES.len());
        assert_eq!(values(REWARD_OPTIONS), EVERY_REWARD);
        assert_eq!(values(AUTO_TASK_OPTIONS), EVERY_AUTO_TASK);
        assert_eq!(values(TASK_GROUP_OPTIONS), EVERY_TASK_GROUP);
    }

    #[test]
    fn nothing_completes_while_auto_complete_is_off() {
        let quest = serde_json::json!({ "config": { "rewards_config": { "rewards": [{ "type": ORBS }] } } });
        let on = PluginSettings::resolve(
            META.settings,
            serde_json::json!({ "auto_complete_quests": true })
                .as_object()
                .unwrap(),
        )
        .unwrap();

        assert!(!Automation::default().completes(&Quest(&quest), WATCH_VIDEO));
        assert!(Automation::from_settings(&on).completes(&Quest(&quest), WATCH_VIDEO));
    }
}
