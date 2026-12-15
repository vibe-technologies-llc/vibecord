use std::collections::BTreeSet;

use toml_edit::{Array, Item, TableLike, value};

const QUESTIFY: &str = "questify";

const HIDDEN_REWARDS: &str = "hidden_rewards";
const HIDDEN_TASKS: &str = "hidden_tasks";
const AUTO_COMPLETE_REWARDS: &str = "auto_complete_rewards";
const AUTO_COMPLETE_TASKS: &str = "auto_complete_tasks";
const RETIRED_COMBINATIONS: &str = "auto_complete_quest_combinations";

const RETIRED_REWARD_SWITCHES: [(&str, &str); 5] = [
    ("hide_orbs", "orbs"),
    ("hide_nitro", "nitro"),
    ("hide_reward_codes", "codes"),
    ("hide_in_game_items", "in-game"),
    ("hide_collectibles", "collectibles"),
];
const RETIRED_TASK_SWITCHES: [(&str, &str); 4] = [
    ("hide_video_quests", "video"),
    ("hide_play_quests", "play"),
    ("hide_stream_quests", "stream"),
    ("hide_achievement_quests", "achievement"),
];

const REWARDS: [(u64, &str); 5] = [
    (4, "orbs"),
    (5, "nitro"),
    (1, "codes"),
    (2, "in-game"),
    (3, "collectibles"),
];
const AUTO_TASKS: [(&str, &str); 7] = [
    ("WATCH_VIDEO", "watch-video"),
    ("WATCH_VIDEO_ON_MOBILE", "watch-video-on-mobile"),
    ("ACHIEVEMENT_IN_ACTIVITY", "achievement-in-activity"),
    ("PLAY_ACTIVITY", "play-activity"),
    ("PLAY_ON_DESKTOP", "play-on-desktop"),
    ("PLAY_ON_PLAYSTATION", "play-on-playstation"),
    ("PLAY_ON_XBOX", "play-on-xbox"),
];
const EVERY_TASK_TYPE: [&str; 10] = [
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
const EVERY_PAIR: &str = "all";

pub fn migrate(questify: &mut dyn TableLike) {
    let hidden_rewards = retire_switches(questify, &RETIRED_REWARD_SWITCHES);
    let hidden_tasks = retire_switches(questify, &RETIRED_TASK_SWITCHES);

    insert_list(questify, HIDDEN_REWARDS, &hidden_rewards);
    insert_list(questify, HIDDEN_TASKS, &hidden_tasks);

    let Some(combinations) = questify.remove(RETIRED_COMBINATIONS) else {
        return;
    };
    let Some(text) = combinations.as_str() else {
        return;
    };

    if text.trim().eq_ignore_ascii_case(EVERY_PAIR) {
        return;
    }

    let pairs = parse_pairs(text);

    let rewards: Vec<&str> = REWARDS
        .iter()
        .filter(|(code, _)| pairs.iter().any(|(reward, _)| reward == code))
        .map(|(_, name)| *name)
        .collect();
    let tasks: Vec<&str> = AUTO_TASKS
        .iter()
        .filter(|(task, _)| pairs.iter().any(|(_, picked)| picked == task))
        .map(|(_, name)| *name)
        .collect();

    insert_list(questify, AUTO_COMPLETE_REWARDS, &rewards);
    insert_list(questify, AUTO_COMPLETE_TASKS, &tasks);
}

pub fn questify_table(table: &mut toml_edit::Table) -> Option<&mut dyn TableLike> {
    table
        .get_mut(super::PLUGINS_KEY)
        .and_then(Item::as_table_like_mut)?
        .get_mut(QUESTIFY)
        .and_then(Item::as_table_like_mut)
}

fn retire_switches(
    questify: &mut dyn TableLike,
    switches: &[(&str, &'static str)],
) -> Vec<&'static str> {
    switches
        .iter()
        .filter_map(|(key, entry)| {
            let on = questify.remove(key)?.as_bool()?;

            on.then_some(*entry)
        })
        .collect()
}

fn insert_list(questify: &mut dyn TableLike, key: &str, entries: &[&str]) {
    if questify.contains_key(key) {
        return;
    }

    questify.insert(key, value(entries.iter().copied().collect::<Array>()));
}

fn parse_pairs(raw: &str) -> BTreeSet<(u64, &'static str)> {
    let rewards = || REWARDS.iter().map(|(code, _)| *code);
    let auto_tasks = || AUTO_TASKS.iter().map(|(task, _)| *task);
    let mut parsed = BTreeSet::new();

    for token in raw.split([',', '|', ';', ' ', '\n', '\t']) {
        let token = token.trim();

        if token.is_empty() {
            continue;
        }

        let lower = token.to_ascii_lowercase();

        if let Some(reward) = lower.strip_prefix("reward:") {
            if let Some(reward) = known_reward(reward) {
                parsed.extend(auto_tasks().map(|task| (reward, task)));
            }

            continue;
        }

        if let Some(task) = lower.strip_prefix("task:") {
            let task = task.trim().to_ascii_uppercase();

            if let Some(task) = auto_tasks().find(|known| *known == task) {
                parsed.extend(rewards().map(|reward| (reward, task)));
            }

            continue;
        }

        let Some((first, second)) = token.split_once(':') else {
            continue;
        };

        let pair = match (known_reward(first), known_reward(second)) {
            (Some(reward), _) => Some((reward, second)),
            (None, Some(reward)) => Some((reward, first)),
            (None, None) => None,
        };

        if let Some((reward, task)) = pair {
            parsed.extend(
                matching_tasks(&task.trim().to_ascii_uppercase())
                    .into_iter()
                    .map(|task| (reward, task)),
            );
        }
    }

    parsed
}

fn known_reward(text: &str) -> Option<u64> {
    text.trim()
        .parse()
        .ok()
        .filter(|reward| REWARDS.iter().any(|(code, _)| code == reward))
}

fn matching_tasks(prefix: &str) -> Vec<&'static str> {
    if EVERY_TASK_TYPE.contains(&prefix) {
        return EVERY_TASK_TYPE
            .into_iter()
            .filter(|task| *task == prefix)
            .collect();
    }

    if prefix.is_empty() {
        return Vec::new();
    }

    EVERY_TASK_TYPE
        .into_iter()
        .filter(|task| task.starts_with(prefix))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn migrated(questify: &str) -> toml_edit::Table {
        let mut document: toml_edit::DocumentMut =
            format!("[plugins.questify]\n{questify}").parse().unwrap();

        if let Some(table) = questify_table(document.as_table_mut()) {
            migrate(table);
        }

        document
            .as_table()
            .get("plugins")
            .and_then(Item::as_table)
            .and_then(|plugins| plugins.get("questify"))
            .and_then(Item::as_table)
            .cloned()
            .unwrap()
    }

    fn list(table: &toml_edit::Table, key: &str) -> Option<Vec<String>> {
        table.get(key).and_then(Item::as_array).map(|array| {
            array
                .iter()
                .filter_map(|item| item.as_str().map(str::to_owned))
                .collect()
        })
    }

    #[test]
    fn hide_switches_become_the_two_lists() {
        let table = migrated(
            "hide_orbs = true\nhide_nitro = false\nhide_collectibles = true\n\
             hide_video_quests = true\nhide_stream_quests = true\nhide_claimed = true\n",
        );

        assert_eq!(
            list(&table, HIDDEN_REWARDS),
            Some(vec!["orbs".to_owned(), "collectibles".to_owned()])
        );
        assert_eq!(
            list(&table, HIDDEN_TASKS),
            Some(vec!["video".to_owned(), "stream".to_owned()])
        );
        assert!(!table.contains_key("hide_orbs"));
        assert!(!table.contains_key("hide_nitro"));
        assert!(!table.contains_key("hide_video_quests"));
        assert_eq!(
            table.get("hide_claimed").and_then(Item::as_bool),
            Some(true)
        );
    }

    #[test]
    fn selected_pairs_become_their_rewards_and_tasks() {
        let table =
            migrated("auto_complete_quest_combinations = \"4:WATCH_VIDEO,5:PLAY_ON_DESKTOP\"\n");

        assert_eq!(
            list(&table, AUTO_COMPLETE_REWARDS),
            Some(vec!["orbs".to_owned(), "nitro".to_owned()])
        );
        assert_eq!(
            list(&table, AUTO_COMPLETE_TASKS),
            Some(vec!["watch-video".to_owned(), "play-on-desktop".to_owned()])
        );
        assert!(!table.contains_key(RETIRED_COMBINATIONS));
    }

    #[test]
    fn the_older_text_forms_still_read() {
        let table =
            migrated("auto_complete_quest_combinations = \"reward:1 task:play_on_xbox WATCH:3\"\n");

        let every_reward = REWARDS.iter().map(|(_, name)| (*name).to_owned()).collect();

        assert_eq!(list(&table, AUTO_COMPLETE_REWARDS), Some(every_reward));
        assert_eq!(
            list(&table, AUTO_COMPLETE_TASKS).map(|tasks| tasks.len()),
            Some(AUTO_TASKS.len())
        );
    }

    #[test]
    fn every_pair_keeps_the_defaults_and_nothing_selects_nothing() {
        let every = migrated("auto_complete_quest_combinations = \"all\"\n");
        let none = migrated("auto_complete_quest_combinations = \"\"\n");

        assert!(!every.contains_key(AUTO_COMPLETE_REWARDS));
        assert!(!every.contains_key(AUTO_COMPLETE_TASKS));
        assert!(!every.contains_key(RETIRED_COMBINATIONS));
        assert_eq!(list(&none, AUTO_COMPLETE_REWARDS), Some(Vec::new()));
        assert_eq!(list(&none, AUTO_COMPLETE_TASKS), Some(Vec::new()));
    }

    #[test]
    fn a_list_already_written_is_kept() {
        let table = migrated("hide_orbs = true\nhidden_rewards = [\"nitro\"]\n");

        assert_eq!(list(&table, HIDDEN_REWARDS), Some(vec!["nitro".to_owned()]));
    }
}
