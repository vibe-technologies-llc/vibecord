use serde_json::{Map, Value};
use vibecord_plugin_api::{
    HookContext, Plugin, PluginMeta, PluginSettings, RequestFlow, RequestHead, RestRequest,
    SettingSpec,
};

use crate::routes;

const EXPIRE_AFTER: &str = "expire_after";
const MAX_USES: &str = "max_uses";
const TEMPORARY: &str = "temporary";
const MAX_AGE: &str = "max_age";

const EXPIRY_SECONDS: &[u64] = &[1800, 3600, 21600, 43200, 86400, 604_800, 2_592_000, 0];
const DISCORD_EXPIRIES: &[u64] = &[604_800, 1_209_600, 2_592_000, 5_184_000];
const USE_LIMITS: &[u64] = &[0, 1, 5, 10, 25, 50, 100];

static META: PluginMeta = PluginMeta {
    id: "invite-defaults",
    name: "Invite Defaults",
    description: "Sets the expiry, use limit and temporary membership of new server invites made with Discord's own defaults (7, 14, 30 or 60 days depending on the server, no limit, not temporary). An invite where you chose something else is left as you made it; choosing exactly those defaults by hand cannot be told apart, so your settings apply then too. Stream and activity invites are left alone.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[],
    chat_commands: &[],
    settings: &[
        SettingSpec::choice(
            EXPIRE_AFTER,
            "How long a new invite lasts.",
            "7d",
            &[
                ("30m", "30 minutes"),
                ("1h", "1 hour"),
                ("6h", "6 hours"),
                ("12h", "12 hours"),
                ("1d", "1 day"),
                ("7d", "7 days"),
                ("30d", "30 days"),
                ("never", "Never"),
            ],
        ),
        SettingSpec::choice(
            MAX_USES,
            "How many times a new invite can be used.",
            "0",
            &[
                ("0", "No limit"),
                ("1", "1 use"),
                ("5", "5 uses"),
                ("10", "10 uses"),
                ("25", "25 uses"),
                ("50", "50 uses"),
                ("100", "100 uses"),
            ],
        ),
        SettingSpec::bool(
            TEMPORARY,
            "Remove members who joined through a new invite when they disconnect, unless they were given a role.",
            false,
        ),
    ],
};

#[derive(Clone, Copy, PartialEq, Eq)]
struct Terms {
    max_age: u64,
    max_uses: u64,
    temporary: bool,
}

const DISCORD_DEFAULTS: Terms = Terms {
    max_age: 604_800,
    max_uses: 0,
    temporary: false,
};

impl Terms {
    fn asked_by(body: &Map<String, Value>) -> Option<Self> {
        let max_age = match body.get(MAX_AGE) {
            Some(value) => value.as_u64()?,
            None => DISCORD_DEFAULTS.max_age,
        };
        let max_uses = match body.get(MAX_USES) {
            Some(value) => value.as_u64()?,
            None => DISCORD_DEFAULTS.max_uses,
        };
        let temporary = match body.get(TEMPORARY) {
            Some(value) => value.as_bool()?,
            None => DISCORD_DEFAULTS.temporary,
        };

        Some(Self {
            max_age,
            max_uses,
            temporary,
        })
    }

    fn are_discords_own(self) -> bool {
        DISCORD_EXPIRIES.contains(&self.max_age)
            && self.max_uses == DISCORD_DEFAULTS.max_uses
            && self.temporary == DISCORD_DEFAULTS.temporary
    }

    fn write_into(self, body: &mut Map<String, Value>) {
        body.insert(MAX_AGE.to_owned(), self.max_age.into());
        body.insert(MAX_USES.to_owned(), self.max_uses.into());
        body.insert(TEMPORARY.to_owned(), self.temporary.into());
    }
}

fn is_for_a_stream_or_activity(body: &Map<String, Value>) -> bool {
    ["target_type", "target_application_id"]
        .iter()
        .any(|key| body.get(*key).is_some_and(|value| !value.is_null()))
}

pub struct InviteDefaults {
    chosen: Terms,
}

impl Default for InviteDefaults {
    fn default() -> Self {
        Self {
            chosen: DISCORD_DEFAULTS,
        }
    }
}

impl Plugin for InviteDefaults {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn configure(&mut self, settings: &PluginSettings) {
        self.chosen = Terms {
            max_age: EXPIRY_SECONDS[settings.choice_index(EXPIRE_AFTER)],
            max_uses: USE_LIMITS[settings.choice_index(MAX_USES)],
            temporary: settings.bool(TEMPORARY),
        };
    }

    fn wants_request(&self, head: &RequestHead) -> bool {
        routes::is_invite_create(head)
    }

    fn on_request(&mut self, _context: HookContext<'_>, request: &mut RestRequest) -> RequestFlow {
        let body = request
            .body
            .get_or_insert_with(|| Value::Object(Map::new()));

        let Some(body) = body.as_object_mut() else {
            return RequestFlow::Forward;
        };

        let untouched = Terms::asked_by(body).is_some_and(Terms::are_discords_own);

        if untouched && !is_for_a_stream_or_activity(body) {
            self.chosen.write_into(body);
        }

        RequestFlow::Forward
    }
}

#[cfg(test)]
mod tests {
    use http::Method;
    use serde_json::json;
    use vibecord_plugin_api::{Session, SettingKind};

    use super::*;
    use crate::testing::{configured, context, head, reconfigure, request};

    const CREATE: &str = "/api/v9/channels/5/invites";

    fn forwarded(plugin: &mut InviteDefaults, body: Option<Value>) -> Option<Value> {
        let session = Session::default();
        let mut create = request(Method::POST, CREATE, Value::Null);

        create.body = body;

        if plugin.wants_request(&create.head) {
            plugin.on_request(context(&session), &mut create);
        }

        create.body
    }

    fn client_default() -> Value {
        json!({ "max_age": 604_800, "max_uses": 0, "temporary": false, "flags": 0 })
    }

    #[test]
    fn every_choice_has_a_value() {
        let options = |key| {
            let spec = META.settings.iter().find(|spec| spec.key == key).unwrap();

            let SettingKind::Choice { options, .. } = &spec.kind else {
                panic!("{key} is not a choice");
            };

            options.len()
        };

        assert_eq!(options(EXPIRE_AFTER), EXPIRY_SECONDS.len());
        assert_eq!(options(MAX_USES), USE_LIMITS.len());
    }

    #[test]
    fn each_setting_changes_an_invite_made_with_the_defaults() {
        let cases = [
            (json!({ "expire_after": "30m" }), 1800, 0, false),
            (json!({ "expire_after": "never" }), 0, 0, false),
            (json!({ "max_uses": "25" }), 604_800, 25, false),
            (json!({ "temporary": true }), 604_800, 0, true),
        ];

        for (overrides, max_age, max_uses, temporary) in cases {
            let mut plugin = configured(InviteDefaults::default(), overrides);

            let expected = json!({
                "max_age": max_age,
                "max_uses": max_uses,
                "temporary": temporary,
                "flags": 0,
            });

            assert_eq!(
                forwarded(&mut plugin, Some(client_default())),
                Some(expected)
            );
        }
    }

    #[test]
    fn an_empty_body_counts_as_the_defaults() {
        let mut plugin = configured(InviteDefaults::default(), json!({ "expire_after": "1h" }));

        let expected = Some(json!({ "max_age": 3600, "max_uses": 0, "temporary": false }));

        assert_eq!(forwarded(&mut plugin, None), expected);
        assert_eq!(forwarded(&mut plugin, Some(json!({}))), expected);
    }

    #[test]
    fn a_choice_made_in_the_dialog_is_left_alone() {
        let mut plugin = configured(
            InviteDefaults::default(),
            json!({ "expire_after": "1h", "max_uses": "5", "temporary": true }),
        );

        let chosen = [
            json!({ "max_age": 86400, "max_uses": 0, "temporary": false }),
            json!({ "max_age": 0 }),
            json!({ "max_age": 604_800, "max_uses": 10 }),
            json!({ "max_uses": 0, "temporary": true }),
            json!({ "max_age": "604800" }),
            json!("not an object"),
        ];

        for body in chosen {
            assert_eq!(forwarded(&mut plugin, Some(body.clone())), Some(body));
        }
    }

    #[test]
    fn stream_and_activity_invites_are_left_alone() {
        let mut plugin = configured(InviteDefaults::default(), json!({ "expire_after": "1h" }));

        let invites = [
            json!({ "max_age": 604_800, "target_type": 1, "target_user_id": "7" }),
            json!({ "max_age": 604_800, "target_type": 2, "target_application_id": "8" }),
            json!({ "target_application_id": "8" }),
        ];

        for body in invites {
            assert_eq!(forwarded(&mut plugin, Some(body.clone())), Some(body));
        }

        assert_eq!(
            forwarded(&mut plugin, Some(json!({ "target_type": null }))).unwrap()["max_age"],
            json!(3600)
        );
    }

    #[test]
    fn only_server_channel_invite_creation_is_wanted() {
        let plugin = configured(InviteDefaults::default(), json!({ "expire_after": "1h" }));

        assert!(plugin.wants_request(&head(Method::POST, CREATE)));

        let others = [
            (Method::GET, CREATE),
            (Method::POST, "/api/v9/users/@me/invites"),
            (Method::POST, "/api/v9/channels/5/messages"),
            (Method::PUT, "/api/v9/channels/5/recipients/6"),
        ];

        for (method, path) in others {
            assert!(!plugin.wants_request(&head(method, path)));
        }
    }

    #[test]
    fn every_expiry_discord_uses_by_default_is_replaced() {
        let mut plugin = configured(InviteDefaults::default(), json!({}));

        for max_age in DISCORD_EXPIRIES {
            let sent = json!({ "max_age": max_age, "max_uses": 0, "temporary": false, "flags": 0 });

            assert_eq!(forwarded(&mut plugin, Some(sent)), Some(client_default()));
        }

        reconfigure(&mut plugin, json!({ "expire_after": "30d" }));

        assert_eq!(
            forwarded(&mut plugin, Some(client_default())).unwrap()["max_age"],
            json!(2_592_000)
        );
    }

    #[test]
    fn a_settings_change_applies_to_the_next_invite() {
        let mut plugin = configured(InviteDefaults::default(), json!({ "max_uses": "1" }));

        assert_eq!(
            forwarded(&mut plugin, Some(client_default())).unwrap()["max_uses"],
            json!(1)
        );

        reconfigure(&mut plugin, json!({ "max_uses": "100" }));

        assert_eq!(
            forwarded(&mut plugin, Some(client_default())).unwrap()["max_uses"],
            json!(100)
        );

        reconfigure(&mut plugin, json!({}));

        assert_eq!(
            forwarded(&mut plugin, Some(client_default())),
            Some(client_default())
        );
    }
}
