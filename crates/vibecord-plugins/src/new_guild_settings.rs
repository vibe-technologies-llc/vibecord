use std::collections::{HashMap, HashSet};

use http::Method;
use serde_json::{Value, json};
use vibecord_plugin_api::{
    Dispatch, DispatchFlow, Effect, Fetch, Fetched, HookContext, Notice, Plugin, PluginMeta,
    PluginSettings, SettingKind, SettingSpec, Snowflake, Timestamp,
};

use crate::background;

const JOIN_WINDOW_MILLIS: i64 = 10 * 60 * 1000;
const NOTIFICATION_LEVELS: &[(&str, u64)] = &[
    ("all", 0),
    ("mentions", 1),
    ("nothing", 2),
    ("server-default", 3),
];
const HIGHLIGHTS_DEFAULT: u64 = 0;
const HIGHLIGHTS_OFF: u64 = 1;

static META: PluginMeta = PluginMeta {
    id: "new-guild-settings",
    name: "New Guild Settings",
    description: "Applies your chosen notification settings to every server you join, as soon as you join it.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[],
    chat_commands: &[],
    settings: &[
        SettingSpec {
            key: "mute_server",
            description: "Mute the server.",
            kind: SettingKind::Bool { default: true },
        },
        SettingSpec {
            key: "messages",
            description: "Which messages notify you.",
            kind: SettingKind::Choice {
                default: "mentions",
                options: &["all", "mentions", "nothing", "server-default"],
            },
        },
        SettingSpec {
            key: "suppress_everyone",
            description: "Suppress @everyone and @here.",
            kind: SettingKind::Bool { default: true },
        },
        SettingSpec {
            key: "suppress_roles",
            description: "Suppress every role mention.",
            kind: SettingKind::Bool { default: true },
        },
        SettingSpec {
            key: "suppress_highlights",
            description: "Suppress highlights.",
            kind: SettingKind::Bool { default: true },
        },
        SettingSpec {
            key: "mute_events",
            description: "Mute new events.",
            kind: SettingKind::Bool { default: true },
        },
        SettingSpec {
            key: "mute_mobile_push",
            description: "Turn off mobile push notifications.",
            kind: SettingKind::Bool { default: true },
        },
    ],
};

pub struct NewGuildSettings {
    body: Value,
    known: HashSet<Snowflake>,
    applying: HashMap<Snowflake, String>,
    effects: Vec<Effect>,
}

impl Default for NewGuildSettings {
    fn default() -> Self {
        Self {
            body: json!({}),
            known: HashSet::new(),
            applying: HashMap::new(),
            effects: Vec::new(),
        }
    }
}

fn joined_just_now(guild: &Value, now: Timestamp) -> bool {
    guild
        .get("joined_at")
        .and_then(Value::as_str)
        .and_then(Timestamp::parse_iso8601)
        .is_some_and(|joined| (now.unix_millis - joined.unix_millis).abs() <= JOIN_WINDOW_MILLIS)
}

fn guild_name(guild: &Value) -> String {
    guild
        .get("name")
        .or_else(|| {
            guild
                .get("properties")
                .and_then(|properties| properties.get("name"))
        })
        .and_then(Value::as_str)
        .unwrap_or("a new server")
        .to_owned()
}

impl NewGuildSettings {
    fn learn_ready(&mut self, ready: &Value) {
        self.known.extend(
            ready
                .get("guilds")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|guild| Snowflake::field(guild, "id")),
        );
    }

    fn apply_to(&mut self, context: &HookContext<'_>, guild: &Value) {
        let Some(id) = Snowflake::field(guild, "id") else {
            return;
        };

        if !self.known.insert(id) || guild.get("unavailable") == Some(&json!(true)) {
            return;
        }

        let owned = Snowflake::field(guild, "owner_id")
            .or_else(|| {
                guild
                    .get("properties")
                    .and_then(|properties| Snowflake::field(properties, "owner_id"))
            })
            .is_some_and(|owner| context.session.is_self(owner));

        if owned || !joined_just_now(guild, context.now) {
            return;
        }

        self.applying.insert(id, guild_name(guild));
        background::queue(
            &mut self.effects,
            vec![
                Fetch::discord(Method::PATCH, format!("/users/@me/guilds/{id}/settings"))
                    .json(self.body.clone())
                    .tagged(id.to_string()),
            ],
        );
    }
}

impl Plugin for NewGuildSettings {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn configure(&mut self, settings: &PluginSettings) {
        let messages = settings.text("messages");
        let level = NOTIFICATION_LEVELS
            .iter()
            .find(|(name, _)| *name == messages)
            .map_or(1, |(_, level)| *level);
        let highlights = if settings.bool("suppress_highlights") {
            HIGHLIGHTS_OFF
        } else {
            HIGHLIGHTS_DEFAULT
        };

        self.body = json!({
            "muted": settings.bool("mute_server"),
            "message_notifications": level,
            "suppress_everyone": settings.bool("suppress_everyone"),
            "suppress_roles": settings.bool("suppress_roles"),
            "notify_highlights": highlights,
            "mute_scheduled_events": settings.bool("mute_events"),
            "mobile_push": !settings.bool("mute_mobile_push"),
        });
    }

    fn take_effects(&mut self) -> Vec<Effect> {
        std::mem::take(&mut self.effects)
    }

    fn wants_dispatch(&self, name: &str) -> bool {
        matches!(name, "READY" | "GUILD_CREATE" | "GUILD_DELETE")
    }

    fn on_dispatch(&mut self, context: HookContext<'_>, event: &mut Dispatch) -> DispatchFlow {
        match event.name.as_str() {
            "READY" => self.learn_ready(&event.data),
            "GUILD_DELETE" => {
                let left = event.data.get("unavailable") != Some(&json!(true));

                if let Some(id) = Snowflake::field(&event.data, "id").filter(|_| left) {
                    self.known.remove(&id);
                }
            }
            _ => self.apply_to(&context, &event.data),
        }

        DispatchFlow::Forward
    }

    fn on_background_fetched(
        &mut self,
        _context: HookContext<'_>,
        fetched: &[Fetched],
    ) -> Vec<Dispatch> {
        for item in fetched {
            let Some(name) = item
                .fetch
                .tag
                .parse()
                .ok()
                .and_then(|id: Snowflake| self.applying.remove(&id))
            else {
                continue;
            };

            if !item
                .response()
                .is_some_and(|response| response.is_success())
            {
                self.effects.push(Effect::Notify(Notice::new(
                    "New Guild Settings",
                    format!("Discord did not take your notification settings for {name}."),
                )));
            }
        }

        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use vibecord_plugin_api::{FetchResponse, FetchTarget, Session};

    use super::*;
    use crate::testing::{NOW, configured, context};

    const JUST_NOW: &str = "2025-12-10T20:50:00.000000+00:00";

    fn run(plugin: &mut NewGuildSettings, session: &Session, name: &str, data: Value) {
        let mut event = Dispatch::new(name, Some(1), data);

        plugin.on_dispatch(context(session), &mut event);
    }

    fn fetches(plugin: &mut NewGuildSettings) -> Vec<Fetch> {
        plugin
            .take_effects()
            .into_iter()
            .flat_map(|effect| match effect {
                Effect::Fetch(fetches) => fetches,
                Effect::Notify(_) | Effect::Save(_) | Effect::Gateway(_) | Effect::Timer { .. } => {
                    Vec::new()
                }
            })
            .collect()
    }

    #[test]
    fn the_test_clock_is_inside_the_join_window() {
        assert!(joined_just_now(&json!({ "joined_at": JUST_NOW }), NOW));
        assert!(!joined_just_now(
            &json!({ "joined_at": "2025-12-01T00:00:00+00:00" }),
            NOW
        ));
    }

    #[test]
    fn a_server_joined_now_gets_the_chosen_settings() {
        let mut plugin = configured(
            NewGuildSettings::default(),
            json!({ "messages": "nothing", "suppress_roles": false, "mute_mobile_push": false }),
        );
        let session = Session::default();

        run(
            &mut plugin,
            &session,
            "READY",
            json!({ "guilds": [{ "id": "1" }] }),
        );
        run(
            &mut plugin,
            &session,
            "GUILD_CREATE",
            json!({ "id": "2", "name": "Fresh", "joined_at": JUST_NOW }),
        );

        let requested = fetches(&mut plugin);

        assert_eq!(requested.len(), 1);
        assert_eq!(requested[0].method, Method::PATCH);
        assert_eq!(
            requested[0].target,
            FetchTarget::Discord {
                route: "/users/@me/guilds/2/settings".into()
            }
        );
        assert_eq!(
            requested[0].body,
            Some(json!({
                "muted": true,
                "message_notifications": 2,
                "suppress_everyone": true,
                "suppress_roles": false,
                "notify_highlights": 1,
                "mute_scheduled_events": true,
                "mobile_push": true,
            }))
        );

        run(
            &mut plugin,
            &session,
            "GUILD_CREATE",
            json!({ "id": "2", "name": "Fresh", "joined_at": JUST_NOW }),
        );

        assert!(fetches(&mut plugin).is_empty());
    }

    #[test]
    fn known_old_owned_and_unavailable_servers_are_left_alone() {
        let mut plugin = configured(NewGuildSettings::default(), json!({}));
        let session = Session {
            user_id: Some(Snowflake(7)),
            ..Session::default()
        };

        run(
            &mut plugin,
            &session,
            "READY",
            json!({ "guilds": [{ "id": "1", "unavailable": true }] }),
        );

        for guild in [
            json!({ "id": "1", "joined_at": JUST_NOW }),
            json!({ "id": "3", "joined_at": "2025-01-01T00:00:00+00:00" }),
            json!({ "id": "4", "joined_at": JUST_NOW, "owner_id": "7" }),
            json!({ "id": "5", "joined_at": JUST_NOW, "unavailable": true }),
        ] {
            run(&mut plugin, &session, "GUILD_CREATE", guild);
        }

        assert!(fetches(&mut plugin).is_empty());
    }

    #[test]
    fn a_server_left_and_joined_again_is_set_up_again() {
        let mut plugin = configured(NewGuildSettings::default(), json!({}));
        let session = Session::default();

        run(
            &mut plugin,
            &session,
            "READY",
            json!({ "guilds": [{ "id": "1" }] }),
        );
        run(
            &mut plugin,
            &session,
            "GUILD_DELETE",
            json!({ "id": "1", "unavailable": true }),
        );
        run(
            &mut plugin,
            &session,
            "GUILD_CREATE",
            json!({ "id": "1", "joined_at": JUST_NOW }),
        );

        assert!(fetches(&mut plugin).is_empty());

        run(&mut plugin, &session, "GUILD_DELETE", json!({ "id": "1" }));
        run(
            &mut plugin,
            &session,
            "GUILD_CREATE",
            json!({ "id": "1", "joined_at": JUST_NOW }),
        );

        assert_eq!(fetches(&mut plugin).len(), 1);
    }

    #[test]
    fn a_refusal_is_reported() {
        let mut plugin = configured(NewGuildSettings::default(), json!({}));
        let session = Session::default();

        run(
            &mut plugin,
            &session,
            "GUILD_CREATE",
            json!({ "id": "2", "name": "Fresh", "joined_at": JUST_NOW }),
        );

        let requested = fetches(&mut plugin).remove(0);
        let refused = Fetched {
            fetch: requested,
            result: Ok(FetchResponse {
                status: 403,
                content_type: None,
                body: Vec::new(),
            }),
        };

        assert!(
            plugin
                .on_background_fetched(context(&session), &[refused])
                .is_empty()
        );

        let effects = plugin.take_effects();

        assert!(matches!(
            effects.as_slice(),
            [Effect::Notify(notice)] if notice.body.contains("Fresh")
        ));
    }
}
