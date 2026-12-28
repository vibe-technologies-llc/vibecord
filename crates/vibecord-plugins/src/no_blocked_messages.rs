use std::collections::HashSet;

use serde_json::Value;
use vibecord_plugin_api::{
    Dispatch, DispatchFlow, HookContext, Plugin, PluginMeta, PluginSettings, RequestHead,
    RestResponse, SettingSpec, Snowflake,
};

use crate::{carriers, routes, terms};

const IGNORED_USERS: &str = "ignored_users";
const HIDE_REPLIES: &str = "hide_replies";
const ALLOW_AUTOMOD: &str = "allow_automod";
const COLLAPSE_INSTEAD: &str = "collapse_instead";
const AUTOMOD_ACTION: u64 = 24;

static META: PluginMeta = PluginMeta {
    id: "no-blocked-messages",
    name: "No Blocked Messages",
    description: "Hides messages from blocked users entirely instead of collapsing them.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[],
    chat_commands: &[],
    settings: &[
        SettingSpec::bool(IGNORED_USERS, "Also hide the people you ignore.", false),
        SettingSpec::bool(HIDE_REPLIES, "Also hide replies to hidden messages.", false),
        SettingSpec::bool(
            ALLOW_AUTOMOD,
            "Let AutoMod's alerts about hidden people through.",
            false,
        ),
        SettingSpec::text(
            COLLAPSE_INSTEAD,
            "Ids of people whose messages Discord should collapse as usual instead, separated by commas.",
            "",
        ),
    ],
};

#[derive(Default)]
pub struct NoBlockedMessages {
    ignored_users: bool,
    hide_replies: bool,
    allow_automod: bool,
    collapsed: HashSet<Snowflake>,
}

impl NoBlockedMessages {
    fn is_hidden_author(&self, context: HookContext<'_>, message: &Value) -> bool {
        carriers::author_of(message).is_some_and(|author| {
            let listed = context.session.blocked_users.contains(&author)
                || self.ignored_users && context.session.ignored_users.contains(&author);

            listed && !self.collapsed.contains(&author)
        })
    }

    fn hides(&self, context: HookContext<'_>, message: &Value) -> bool {
        let automod = message.get("type").and_then(Value::as_u64) == Some(AUTOMOD_ACTION);

        if self.allow_automod && automod {
            return false;
        }

        self.is_hidden_author(context, message)
            || self.hide_replies
                && message
                    .get("referenced_message")
                    .is_some_and(|referenced| self.is_hidden_author(context, referenced))
    }
}

impl Plugin for NoBlockedMessages {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn configure(&mut self, settings: &PluginSettings) {
        self.ignored_users = settings.bool(IGNORED_USERS);
        self.hide_replies = settings.bool(HIDE_REPLIES);
        self.allow_automod = settings.bool(ALLOW_AUTOMOD);
        self.collapsed = terms::ids(settings.text(COLLAPSE_INSTEAD));
    }

    fn wants_dispatch(&self, name: &str) -> bool {
        carriers::is_message_event(name)
    }

    fn on_dispatch(&mut self, context: HookContext<'_>, event: &mut Dispatch) -> DispatchFlow {
        if self.hides(context, &event.data) {
            DispatchFlow::Drop
        } else {
            DispatchFlow::Forward
        }
    }

    fn wants_response(&self, head: &RequestHead) -> bool {
        routes::is_message_list(head)
    }

    fn on_response(
        &mut self,
        context: HookContext<'_>,
        _head: &RequestHead,
        response: &mut RestResponse,
    ) {
        for message in carriers::page_messages(response) {
            if self.hides(context, message) {
                carriers::blank(message);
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

    fn session() -> Session {
        let mut session = Session::default();

        session.blocked_users.insert(Snowflake(7));
        session.ignored_users.insert(Snowflake(9));
        session
    }

    fn plugin(settings: Value) -> NoBlockedMessages {
        configured(NoBlockedMessages::default(), settings)
    }

    fn message(author: &str) -> Value {
        json!({ "author": { "id": author }, "content": "x", "type": 0 })
    }

    fn reply_to(author: &str) -> Value {
        let mut reply = message("8");

        reply["referenced_message"] = message(author);
        reply
    }

    fn dropped(plugin: &mut NoBlockedMessages, data: Value) -> bool {
        let session = session();
        let mut event = Dispatch::new("MESSAGE_CREATE", Some(1), data);

        plugin.on_dispatch(context(&session), &mut event) == DispatchFlow::Drop
    }

    #[test]
    fn drops_only_blocked_authors_by_default() {
        let mut plugin = plugin(json!({}));

        assert!(dropped(&mut plugin, message("7")));
        assert!(!dropped(&mut plugin, message("8")));
        assert!(!dropped(&mut plugin, message("9")));
        assert!(!dropped(&mut plugin, reply_to("7")));
    }

    #[test]
    fn ignored_users_replies_and_automod_follow_their_settings() {
        let mut wide = plugin(json!({ "ignored_users": true, "hide_replies": true }));
        let mut alerts = plugin(json!({ "allow_automod": true }));
        let mut automod = message("7");

        automod["type"] = json!(24);

        assert!(dropped(&mut wide, message("9")));
        assert!(dropped(&mut wide, reply_to("7")));
        assert!(dropped(&mut wide, reply_to("9")));
        assert!(!dropped(&mut wide, reply_to("8")));
        assert!(dropped(&mut wide, automod.clone()));
        assert!(!dropped(&mut alerts, automod));
    }

    #[test]
    fn listed_people_are_left_for_discord_to_collapse() {
        let mut plugin = plugin(json!({ "collapse_instead": "7", "hide_replies": true }));

        assert!(!dropped(&mut plugin, message("7")));
        assert!(!dropped(&mut plugin, reply_to("7")));
    }

    #[test]
    fn loaded_pages_keep_their_length_and_lose_the_content() {
        let session = session();
        let mut plugin = plugin(json!({ "hide_replies": true }));
        let mut response = RestResponse {
            status: 200,
            body: Some(json!([message("7"), reply_to("7"), message("8"), 5])),
        };
        let listing = head(Method::GET, "/api/v9/channels/1/messages");

        assert!(plugin.wants_response(&listing));

        plugin.on_response(context(&session), &listing, &mut response);

        let page = response.body.unwrap();

        assert_eq!(page.as_array().unwrap().len(), 4);
        assert_eq!(page[0]["content"], "");
        assert_eq!(page[1]["content"], "");
        assert_eq!(page[2]["content"], "x");
    }
}
