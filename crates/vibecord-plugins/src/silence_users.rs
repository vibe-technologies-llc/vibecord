use std::collections::HashSet;

use serde_json::{Value, json};
use vibecord_plugin_api::{
    Dispatch, DispatchFlow, HookContext, Plugin, PluginMeta, PluginSettings, RequestHead,
    RestResponse, SettingSpec, Snowflake,
};

use crate::{carriers, routes, terms};

const USERS: &str = "users";

static META: PluginMeta = PluginMeta {
    id: "silence-users",
    name: "Silence Users",
    description: "Messages from chosen people never ping or badge you.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[],
    chat_commands: &[],
    settings: &[SettingSpec::text(
        USERS,
        "Ids of the people to silence, separated by commas.",
        "",
    )],
};

#[derive(Default)]
pub struct SilenceUsers {
    users: HashSet<Snowflake>,
}

impl SilenceUsers {
    fn silence(&self, message: &mut Value) {
        if !carriers::author_of(message).is_some_and(|author| self.users.contains(&author)) {
            return;
        }

        for (field, silent) in [
            ("mentions", json!([])),
            ("mention_roles", json!([])),
            ("mention_everyone", json!(false)),
        ] {
            if let Some(value) = message.get_mut(field) {
                *value = silent;
            }
        }
    }
}

impl Plugin for SilenceUsers {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn configure(&mut self, settings: &PluginSettings) {
        self.users = terms::ids(settings.text(USERS));
    }

    fn wants_dispatch(&self, name: &str) -> bool {
        !self.users.is_empty() && carriers::is_message_event(name)
    }

    fn on_dispatch(&mut self, _context: HookContext<'_>, event: &mut Dispatch) -> DispatchFlow {
        self.silence(&mut event.data);

        DispatchFlow::Forward
    }

    fn wants_response(&self, head: &RequestHead) -> bool {
        !self.users.is_empty() && routes::is_message_list(head)
    }

    fn on_response(
        &mut self,
        _context: HookContext<'_>,
        _head: &RequestHead,
        response: &mut RestResponse,
    ) {
        for message in carriers::page_messages(response) {
            self.silence(message);
        }
    }
}

#[cfg(test)]
mod tests {
    use http::Method;
    use vibecord_plugin_api::Session;

    use super::*;
    use crate::testing::{configured, context, head};

    fn message(author: &str) -> Value {
        json!({
            "author": { "id": author },
            "mentions": [{ "id": "1" }],
            "mention_roles": ["2"],
            "mention_everyone": true,
        })
    }

    #[test]
    fn listed_authors_mention_nobody_in_events_and_pages() {
        let mut plugin = configured(SilenceUsers::default(), json!({ "users": "7" }));
        let session = Session::default();
        let mut event = Dispatch::new("MESSAGE_CREATE", Some(1), message("7"));
        let mut response = RestResponse {
            status: 200,
            body: Some(json!([message("7"), message("8"), { "content": 1 }])),
        };

        plugin.on_dispatch(context(&session), &mut event);

        let once = event.data.clone();

        plugin.on_dispatch(context(&session), &mut event);
        plugin.on_response(
            context(&session),
            &head(Method::GET, "/api/v9/channels/1/messages"),
            &mut response,
        );

        let page = response.body.unwrap();

        assert_eq!(once, event.data);
        assert_eq!(once["mentions"], json!([]));
        assert_eq!(once["mention_roles"], json!([]));
        assert_eq!(once["mention_everyone"], false);
        assert_eq!(page[0], once);
        assert_eq!(page[1], message("8"));
        assert!(!SilenceUsers::default().wants_dispatch("MESSAGE_CREATE"));
    }
}
