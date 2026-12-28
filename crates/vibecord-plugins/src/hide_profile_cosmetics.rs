use serde_json::{Map, Value};
use vibecord_plugin_api::{
    Dispatch, DispatchFlow, HookContext, Plugin, PluginMeta, PluginSettings, RequestHead,
    RestResponse, SettingSpec, Snowflake,
};

use crate::{carriers, routes};

const HIDE: &str = "hide";
const DECORATIONS: &str = "avatar-decorations";
const NAMEPLATES: &str = "nameplates";
const EFFECTS: &str = "profile-effects";
const TAGS: &str = "clan-tags";

static META: PluginMeta = PluginMeta {
    id: "hide-profile-cosmetics",
    name: "Hide Profile Cosmetics",
    description: "Removes other people's avatar decorations, nameplates, profile effects and server tags. Yours stay.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[],
    chat_commands: &[],
    settings: &[SettingSpec::list(
        HIDE,
        "What to remove from other people.",
        &[DECORATIONS, NAMEPLATES, EFFECTS, TAGS],
        &[
            (DECORATIONS, "Avatar decorations"),
            (NAMEPLATES, "Nameplates"),
            (EFFECTS, "Profile effects"),
            (TAGS, "Server tags"),
        ],
    )],
};

#[derive(Default)]
pub struct HideProfileCosmetics {
    fields: Vec<&'static str>,
    nameplates: bool,
}

fn null(object: &mut Map<String, Value>, field: &str) {
    if let Some(value) = object.get_mut(field) {
        *value = Value::Null;
    }
}

impl HideProfileCosmetics {
    fn is_off(&self) -> bool {
        self.fields.is_empty() && !self.nameplates
    }

    fn strip(&self, context: HookContext<'_>, value: &mut Value) {
        if context.session.user_id.is_none() {
            return;
        }

        carriers::each_object(value, &mut |object, owner: Option<Snowflake>| {
            if owner.is_some_and(|owner| context.session.is_self(owner)) {
                return;
            }

            for field in &self.fields {
                null(object, field);
            }

            if self.nameplates
                && let Some(Value::Object(collectibles)) = object.get_mut("collectibles")
            {
                null(collectibles, "nameplate");
            }
        });
    }
}

impl Plugin for HideProfileCosmetics {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn configure(&mut self, settings: &PluginSettings) {
        let chosen: [(&str, &[&'static str]); 3] = [
            (
                DECORATIONS,
                &["avatar_decoration_data", "avatar_decoration"],
            ),
            (EFFECTS, &["profile_effect"]),
            (TAGS, &["clan", "primary_guild"]),
        ];

        self.fields = chosen
            .iter()
            .filter(|(option, _)| settings.contains(HIDE, option))
            .flat_map(|(_, fields)| fields.iter().copied())
            .collect();
        self.nameplates = settings.contains(HIDE, NAMEPLATES);
    }

    fn wants_dispatch(&self, name: &str) -> bool {
        !self.is_off()
            && (carriers::USER_EVENTS.contains(&name) || name == "GUILD_MEMBER_LIST_UPDATE")
    }

    fn on_dispatch(&mut self, context: HookContext<'_>, event: &mut Dispatch) -> DispatchFlow {
        self.strip(context, &mut event.data);

        DispatchFlow::Forward
    }

    fn wants_response(&self, head: &RequestHead) -> bool {
        !self.is_off() && (routes::is_message_list(head) || routes::is_profile(head))
    }

    fn on_response(
        &mut self,
        context: HookContext<'_>,
        head: &RequestHead,
        response: &mut RestResponse,
    ) {
        let Some(body) = response.body.as_mut() else {
            return;
        };

        if routes::is_profile(head) && carriers::is_own_profile(context, head, body) {
            return;
        }

        self.strip(context, body);
    }
}

#[cfg(test)]
mod tests {
    use http::Method;
    use serde_json::json;
    use vibecord_plugin_api::Session;

    use super::*;
    use crate::testing::{configured, context, head};

    fn session() -> Session {
        Session {
            user_id: Some(Snowflake(1)),
            ..Session::default()
        }
    }

    fn user(id: &str) -> Value {
        json!({
            "id": id,
            "username": "u",
            "avatar_decoration_data": { "asset": "a" },
            "collectibles": { "nameplate": { "asset": "n" } },
            "primary_guild": { "tag": "TAG" },
        })
    }

    fn plugin(settings: Value) -> HideProfileCosmetics {
        configured(HideProfileCosmetics::default(), settings)
    }

    fn run(plugin: &mut HideProfileCosmetics, name: &str, data: Value) -> Value {
        let mut event = Dispatch::new(name, Some(1), data);

        plugin.on_dispatch(context(&session()), &mut event);

        event.data
    }

    #[test]
    fn others_lose_cosmetics_and_you_keep_yours() {
        let mut plugin = plugin(json!({}));
        let message = json!({
            "author": user("1"),
            "member": { "roles": [], "avatar_decoration_data": {} },
            "mentions": [user("2")],
        });
        let ready = json!({
            "user": user("1"),
            "users": [user("2")],
            "merged_members": [[{ "user_id": "1", "avatar_decoration_data": {} }]],
        });

        let message_once = run(&mut plugin, "MESSAGE_CREATE", message.clone());
        let ready_once = run(&mut plugin, "READY", ready);
        let other = &message_once["mentions"][0];

        assert_eq!(message_once["author"], user("1"));
        assert_eq!(message_once["member"], message["member"]);
        assert_eq!(other["avatar_decoration_data"], Value::Null);
        assert_eq!(other["collectibles"]["nameplate"], Value::Null);
        assert_eq!(other["primary_guild"], Value::Null);
        assert!(other.get("clan").is_none());
        assert_eq!(ready_once["user"], user("1"));
        assert_eq!(
            ready_once["merged_members"][0][0]["avatar_decoration_data"],
            json!({})
        );
        assert_eq!(ready_once["users"][0]["primary_guild"], Value::Null);
        assert_eq!(run(&mut plugin, "READY", ready_once.clone()), ready_once);
    }

    #[test]
    fn only_listed_cosmetics_go_and_own_profiles_stay() {
        let mut plugin = plugin(json!({ "hide": ["profile-effects"] }));
        let other = head(Method::GET, "/api/v9/users/2/profile");
        let own = head(Method::GET, "/api/v9/users/1/profile");
        let profile = |id: &str| {
            json!({
                "user": user(id),
                "user_profile": { "profile_effect": { "id": "5" } },
            })
        };
        let respond = |plugin: &mut HideProfileCosmetics, head: &RequestHead, body: Value| {
            let mut response = RestResponse {
                status: 200,
                body: Some(body),
            };

            plugin.on_response(context(&session()), head, &mut response);

            response.body.unwrap()
        };

        let others = respond(&mut plugin, &other, profile("2"));

        assert_eq!(others["user_profile"]["profile_effect"], Value::Null);
        assert_eq!(others["user"], user("2"));
        assert_eq!(respond(&mut plugin, &other, others.clone()), others);
        assert_eq!(respond(&mut plugin, &own, profile("1")), profile("1"));
    }

    #[test]
    fn nothing_listed_or_no_account_touches_nothing() {
        let mut none = plugin(json!({ "hide": [] }));
        let mut all = plugin(json!({}));
        let mut event = Dispatch::new("MESSAGE_CREATE", None, json!({ "author": user("2") }));

        all.on_dispatch(context(&Session::default()), &mut event);

        assert!(!none.wants_dispatch("READY"));
        assert_eq!(event.data["author"], user("2"));
        assert_eq!(run(&mut none, "READY", json!([1, "x"])), json!([1, "x"]));
    }
}
