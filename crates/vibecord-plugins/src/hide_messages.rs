use serde_json::Value;
use vibecord_plugin_api::{
    CommandReply, Dispatch, DispatchFlow, HookContext, MenuIcon, MessageCommand, MessageInvocation,
    Plugin, PluginMeta, RequestHead, RestResponse, Snowflake,
};

use crate::{bounded::Bounded, local_hide, routes};

const HIDE: &str = "Hide Message";
const MAX_HIDDEN: usize = 2000;

static META: PluginMeta = PluginMeta {
    id: "hide-messages",
    name: "Hide Messages",
    description: "Adds Hide Message to the Apps menu, which takes a message out of view until Discord restarts. Only you stop seeing it.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[MessageCommand {
        name: HIDE,
        description: "Hides the message until Discord restarts.",
        icon: Some(MenuIcon::Hide),
    }],
    chat_commands: &[],
    settings: &[],
};

pub struct HideMessages {
    hidden: Bounded<Snowflake, ()>,
}

impl Default for HideMessages {
    fn default() -> Self {
        Self {
            hidden: Bounded::new(MAX_HIDDEN),
        }
    }
}

impl HideMessages {
    fn is_hidden(&self, message: &Value) -> bool {
        Snowflake::field(message, "id").is_some_and(|id| self.hidden.contains(&id))
    }
}

impl Plugin for HideMessages {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn wants_dispatch(&self, name: &str) -> bool {
        !self.hidden.is_empty() && matches!(name, "MESSAGE_CREATE" | "MESSAGE_UPDATE")
    }

    fn on_dispatch(&mut self, _context: HookContext<'_>, event: &mut Dispatch) -> DispatchFlow {
        if self.is_hidden(&event.data) {
            DispatchFlow::Drop
        } else {
            DispatchFlow::Forward
        }
    }

    fn wants_response(&self, head: &RequestHead) -> bool {
        !self.hidden.is_empty() && routes::is_message_list(head)
    }

    fn on_response(
        &mut self,
        _context: HookContext<'_>,
        _head: &RequestHead,
        response: &mut RestResponse,
    ) {
        if let Some(Value::Array(page)) = response.body.as_mut() {
            page.retain(|message| !self.is_hidden(message));
        }
    }

    fn wants_command_target(&self, _command: &str, _message: Snowflake) -> bool {
        false
    }

    fn on_message_command(
        &mut self,
        _context: HookContext<'_>,
        invocation: &MessageInvocation<'_>,
    ) -> CommandReply {
        self.hidden.insert(invocation.message_id, ());

        CommandReply::quiet().with_dispatch(local_hide::deletion(invocation))
    }
}

#[cfg(test)]
mod tests {
    use http::Method;
    use serde_json::json;
    use vibecord_plugin_api::Session;

    use super::*;
    use crate::testing::{context, head};

    fn hide(plugin: &mut HideMessages) -> CommandReply {
        let session = Session::default();

        plugin.on_message_command(
            context(&session),
            &MessageInvocation {
                command: HIDE,
                message_id: Snowflake(9),
                channel_id: Snowflake(50),
                guild_id: Some(Snowflake(60)),
                message: None,
            },
        )
    }

    #[test]
    fn hiding_quietly_deletes_the_message_locally() {
        let mut plugin = HideMessages::default();

        let reply = hide(&mut plugin);

        assert!(reply.quiet);
        assert_eq!(reply.dispatches[0].name, "MESSAGE_DELETE");
        assert!(local_hide::is_local(&reply.dispatches[0].data));
        assert_eq!(reply.dispatches[0].data["id"], json!("9"));
        assert_eq!(reply.dispatches[0].data["channel_id"], json!("50"));
        assert_eq!(reply.dispatches[0].data["guild_id"], json!("60"));
    }

    #[test]
    fn hidden_messages_stay_out_of_events_and_later_pages() {
        let session = Session::default();
        let mut plugin = HideMessages::default();

        hide(&mut plugin);

        let mut update = Dispatch::new("MESSAGE_UPDATE", Some(1), json!({ "id": "9" }));
        let mut other = Dispatch::new("MESSAGE_UPDATE", Some(2), json!({ "id": "10" }));
        let listing = head(Method::GET, "/api/v9/channels/50/messages");
        let mut response = RestResponse {
            status: 200,
            body: Some(json!([{ "id": "10" }, { "id": "9" }])),
        };

        assert_eq!(
            plugin.on_dispatch(context(&session), &mut update),
            DispatchFlow::Drop
        );
        assert_eq!(
            plugin.on_dispatch(context(&session), &mut other),
            DispatchFlow::Forward
        );

        plugin.on_response(context(&session), &listing, &mut response);

        assert_eq!(response.body, Some(json!([{ "id": "10" }])));
    }

    #[test]
    fn nothing_is_watched_before_a_hide_and_errors_are_left_alone() {
        let session = Session::default();
        let listing = head(Method::GET, "/api/v9/channels/50/messages");
        let mut plugin = HideMessages::default();

        assert!(!plugin.wants_dispatch("MESSAGE_CREATE"));
        assert!(!plugin.wants_response(&listing));

        hide(&mut plugin);

        let mut response = RestResponse {
            status: 403,
            body: Some(json!({ "message": "Missing Access" })),
        };

        plugin.on_response(context(&session), &listing, &mut response);

        assert_eq!(response.body, Some(json!({ "message": "Missing Access" })));
    }
}
