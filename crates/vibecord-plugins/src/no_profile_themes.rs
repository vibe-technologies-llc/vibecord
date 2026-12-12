use serde_json::Value;
use vibecord_plugin_api::{
    HookContext, Plugin, PluginMeta, PluginSettings, RequestHead, RestResponse, SettingKind,
    SettingSpec, Snowflake,
};

use crate::routes;

const PROFILE_SECTIONS: &[&str] = &["user_profile", "guild_member_profile"];
const THEME_FIELD: &str = "theme_colors";
const EFFECT_FIELD: &str = "profile_effect";

static META: PluginMeta = PluginMeta {
    id: "no-profile-themes",
    name: "No Profile Themes",
    description: "Draws other people's profiles in the default colours, without their Nitro profile theme. Your own profile keeps its theme.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[],
    chat_commands: &[],
    settings: &[SettingSpec {
        key: "hide_effects",
        description: "Also hide profile effects, the animations drawn over a profile.",
        kind: SettingKind::Bool { default: false },
    }],
};

#[derive(Default)]
pub struct NoProfileThemes {
    hide_effects: bool,
}

impl NoProfileThemes {
    fn is_own(context: HookContext<'_>, head: &RequestHead, body: &Value) -> bool {
        let route_user = routes::profile_user(head);
        let body_user = body
            .get("user")
            .and_then(|user| Snowflake::field(user, "id"));

        route_user.is_none()
            || [route_user, body_user]
                .into_iter()
                .flatten()
                .any(|id| context.session.is_self(id))
    }
}

impl Plugin for NoProfileThemes {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn configure(&mut self, settings: &PluginSettings) {
        self.hide_effects = settings.bool("hide_effects");
    }

    fn wants_response(&self, head: &RequestHead) -> bool {
        routes::is_profile(head)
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

        if Self::is_own(context, head, body) {
            return;
        }

        let fields: &[&str] = if self.hide_effects {
            &[THEME_FIELD, EFFECT_FIELD]
        } else {
            &[THEME_FIELD]
        };

        for section in PROFILE_SECTIONS {
            let Some(profile) = body.get_mut(*section).and_then(Value::as_object_mut) else {
                continue;
            };

            for field in fields {
                if profile.contains_key(*field) {
                    profile.insert((*field).to_owned(), Value::Null);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use http::Method;
    use serde_json::json;
    use vibecord_plugin_api::Session;

    use super::*;
    use crate::testing::{configured, context, head};

    fn profile() -> Value {
        json!({
            "user": { "id": "7" },
            "user_profile": { "bio": "hi", "theme_colors": [1, 2], "profile_effect": { "id": "3" } },
            "guild_member_profile": { "theme_colors": [4, 5] },
        })
    }

    fn rewritten(plugin: &mut NoProfileThemes, session: &Session, path: &str) -> Value {
        let profile_head = head(Method::GET, path);
        let mut response = RestResponse {
            status: 200,
            body: Some(profile()),
        };

        assert!(plugin.wants_response(&profile_head));

        plugin.on_response(context(session), &profile_head, &mut response);

        response.body.unwrap()
    }

    #[test]
    fn themes_are_dropped_from_other_profiles() {
        let session = Session::default();
        let mut plugin = configured(NoProfileThemes::default(), json!({}));

        let body = rewritten(&mut plugin, &session, "/api/v9/users/7/profile");

        assert_eq!(body["user_profile"]["theme_colors"], Value::Null);
        assert_eq!(body["guild_member_profile"]["theme_colors"], Value::Null);
        assert_eq!(body["user_profile"]["profile_effect"], json!({ "id": "3" }));
        assert_eq!(body["user_profile"]["bio"], json!("hi"));
    }

    #[test]
    fn effects_go_too_when_asked() {
        let session = Session::default();
        let mut plugin = configured(NoProfileThemes::default(), json!({ "hide_effects": true }));

        let body = rewritten(&mut plugin, &session, "/api/v9/users/7/profile");

        assert_eq!(body["user_profile"]["profile_effect"], Value::Null);
        assert!(body["guild_member_profile"].get("profile_effect").is_none());
    }

    #[test]
    fn the_own_profile_keeps_its_theme() {
        let session = Session {
            user_id: Some(Snowflake(7)),
            ..Session::default()
        };
        let mut plugin = configured(NoProfileThemes::default(), json!({}));

        assert_eq!(
            rewritten(&mut plugin, &session, "/api/v9/users/7/profile"),
            profile()
        );
        assert_eq!(
            rewritten(
                &mut plugin,
                &Session::default(),
                "/api/v9/users/@me/profile"
            ),
            profile()
        );
        assert!(!plugin.wants_response(&head(Method::GET, "/api/v9/users/7")));
        assert!(!plugin.wants_response(&head(Method::PATCH, "/api/v9/users/@me/profile")));
    }
}
