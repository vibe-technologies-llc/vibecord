use http::Method;
use vibecord_plugin_api::{
    HookContext, Plugin, PluginMeta, RequestFlow, RequestHead, RestRequest, SyntheticResponse,
};

static META: PluginMeta = PluginMeta {
    id: "silent-typing",
    name: "Silent Typing",
    description: "Stops the client from telling others that you are typing, and from showing you \
                  as typing yourself.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[],
    chat_commands: &[],
    settings: &[],
};

pub struct SilentTyping;

impl Plugin for SilentTyping {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn wants_request(&self, head: &RequestHead) -> bool {
        head.matches(&Method::POST, &["channels", "*", "typing"])
    }

    fn on_request(&mut self, _context: HookContext<'_>, _request: &mut RestRequest) -> RequestFlow {
        RequestFlow::Respond(SyntheticResponse::no_content())
    }
}

#[cfg(test)]
mod tests {
    use vibecord_plugin_api::Session;

    use super::*;
    use crate::testing::{context, head, request};

    #[test]
    fn swallows_typing_requests_only() {
        let mut plugin = SilentTyping;
        let session = Session::default();

        assert!(plugin.wants_request(&head(Method::POST, "/api/v9/channels/1/typing")));
        assert!(!plugin.wants_request(&head(Method::POST, "/api/v9/channels/1/messages")));
        assert_eq!(
            plugin.on_request(
                context(&session),
                &mut request(
                    Method::POST,
                    "/api/v9/channels/1/typing",
                    serde_json::json!({})
                )
            ),
            RequestFlow::Respond(SyntheticResponse::no_content())
        );
    }
}
