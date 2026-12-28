use toml_edit::{Array, Item, TableLike, value};
use vibecord_control::known::platform_indicators;

use super::PLUGINS_KEY;

struct Switch {
    key: &'static str,
    entry: &'static str,
    default: bool,
}

const fn on(key: &'static str, entry: &'static str) -> Switch {
    Switch {
        key,
        entry,
        default: true,
    }
}

const fn off(key: &'static str, entry: &'static str) -> Switch {
    Switch {
        key,
        entry,
        default: false,
    }
}

struct Group {
    plugin: &'static str,
    list: &'static str,
    switches: &'static [Switch],
}

const GROUPS: [Group; 5] = [
    Group {
        plugin: "reverse-image-search",
        list: "engines",
        switches: &[
            on("google_lens", "google-lens"),
            on("yandex", "yandex"),
            on("saucenao", "saucenao"),
            on("tineye", "tineye"),
            off("bing", "bing"),
            off("iqdb", "iqdb"),
            off("imgops", "imgops"),
        ],
    },
    Group {
        plugin: platform_indicators::ID,
        list: "places",
        switches: &[
            on("member_list", "member-list"),
            on("messages", "messages"),
            on("friends_page", "friends-page"),
            on("active_now", "active-now"),
            on("dm_list", "dm-list"),
            on("profiles", "profiles"),
        ],
    },
    Group {
        plugin: "ignore-activities",
        list: "hidden_kinds",
        switches: &[
            off("hide_playing", "playing"),
            off("hide_streaming", "streaming"),
            off("hide_listening", "listening"),
            off("hide_watching", "watching"),
            off("hide_competing", "competing"),
        ],
    },
    Group {
        plugin: "relationship-notifier",
        list: "notify_about",
        switches: &[
            on("friends", "friends"),
            on("friend_requests", "friend-requests"),
            on("guilds", "servers"),
            on("groups", "groups"),
        ],
    },
    Group {
        plugin: "auto-dnd-while-playing",
        list: "leave_alone",
        switches: &[on("exclude_invisible", "invisible")],
    },
];

const MUSIC_RICH_PRESENCE: &str = "music-rich-presence";
const RETIRED_LISTENING: &str = "listening";
const ACTIVITY_TYPE: &str = "activity_type";
const LISTENING: &str = "listening";
const PLAYING: &str = "playing";

pub fn migrate(table: &mut toml_edit::Table) {
    for group in &GROUPS {
        if let Some(plugin) = plugin_table(table, group.plugin) {
            fold(plugin, group);
        }
    }

    if let Some(music) = plugin_table(table, MUSIC_RICH_PRESENCE) {
        activity_type_from_switch(music);
    }
}

fn plugin_table<'a>(table: &'a mut toml_edit::Table, id: &str) -> Option<&'a mut dyn TableLike> {
    table
        .get_mut(PLUGINS_KEY)
        .and_then(Item::as_table_like_mut)?
        .get_mut(id)
        .and_then(Item::as_table_like_mut)
}

fn fold(plugin: &mut dyn TableLike, group: &Group) {
    let mut found = false;
    let mut entries = Array::new();

    for switch in group.switches {
        let stored = plugin.remove(switch.key);

        found |= stored.is_some();

        if stored
            .and_then(|item| item.as_bool())
            .unwrap_or(switch.default)
        {
            entries.push(switch.entry);
        }
    }

    if found && !plugin.contains_key(group.list) {
        plugin.insert(group.list, value(entries));
    }
}

fn activity_type_from_switch(music: &mut dyn TableLike) {
    let Some(listening) = music.remove(RETIRED_LISTENING) else {
        return;
    };

    if music.contains_key(ACTIVITY_TYPE) {
        return;
    }

    let kind = if listening.as_bool().unwrap_or(true) {
        LISTENING
    } else {
        PLAYING
    };

    music.insert(ACTIVITY_TYPE, value(kind));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn migrated(text: &str) -> toml_edit::DocumentMut {
        let mut document: toml_edit::DocumentMut = text.parse().unwrap();

        migrate(document.as_table_mut());

        document
    }

    fn list(document: &toml_edit::DocumentMut, plugin: &str, key: &str) -> Vec<String> {
        document[PLUGINS_KEY][plugin][key]
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| entry.as_str().unwrap().to_owned())
            .collect()
    }

    #[test]
    fn switches_become_a_list_with_unset_ones_at_their_default() {
        let document = migrated(
            "[plugins.reverse-image-search]\nyandex = false\nbing = true\n\n\
             [plugins.ignore-activities]\nhide_listening = true\nnames = \"Spotify\"\n",
        );

        assert_eq!(
            list(&document, "reverse-image-search", "engines"),
            ["google-lens", "saucenao", "tineye", "bing"]
        );
        assert_eq!(
            list(&document, "ignore-activities", "hidden_kinds"),
            ["listening"]
        );
        assert_eq!(
            document[PLUGINS_KEY]["ignore-activities"]["names"].as_str(),
            Some("Spotify")
        );
        assert!(
            document[PLUGINS_KEY]["reverse-image-search"]
                .get("yandex")
                .is_none()
        );
    }

    #[test]
    fn a_table_without_the_switches_keeps_its_defaults() {
        let document = migrated("[plugins.platform-indicators]\nenabled = true\n");

        assert!(
            document[PLUGINS_KEY]["platform-indicators"]
                .get("places")
                .is_none()
        );
    }

    #[test]
    fn every_retired_group_lands_in_its_list() {
        let document = migrated(
            "[plugins.platform-indicators]\nmessages = false\nactive_now = false\n\n\
             [plugins.relationship-notifier]\nguilds = false\n\n\
             [plugins.auto-dnd-while-playing]\nexclude_invisible = false\n",
        );

        assert_eq!(
            list(&document, "platform-indicators", "places"),
            ["member-list", "friends-page", "dm-list", "profiles"]
        );
        assert_eq!(
            list(&document, "relationship-notifier", "notify_about"),
            ["friends", "friend-requests", "groups"]
        );
        assert!(list(&document, "auto-dnd-while-playing", "leave_alone").is_empty());
    }

    #[test]
    fn the_listening_switch_becomes_an_activity_type() {
        let playing = migrated("[plugins.music-rich-presence]\nlistening = false\n");
        let listening = migrated("[plugins.music-rich-presence]\nlistening = true\n");

        assert_eq!(
            playing[PLUGINS_KEY][MUSIC_RICH_PRESENCE][ACTIVITY_TYPE].as_str(),
            Some(PLAYING)
        );
        assert_eq!(
            listening[PLUGINS_KEY][MUSIC_RICH_PRESENCE][ACTIVITY_TYPE].as_str(),
            Some(LISTENING)
        );
        assert!(
            playing[PLUGINS_KEY][MUSIC_RICH_PRESENCE]
                .get(RETIRED_LISTENING)
                .is_none()
        );
    }
}
