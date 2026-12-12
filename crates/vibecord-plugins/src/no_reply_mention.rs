use serde_json::{Value, json};
use vibecord_plugin_api::{HookContext, Plugin, PluginMeta, RequestFlow, RequestHead, RestRequest};

use crate::routes;

static META: PluginMeta = PluginMeta {
    id: "no-reply-mention",
    name: "No Reply Mention",
    description: "Turns off the reply ping by default when replying to a message.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[],
    chat_commands: &[],
    settings: &[],
};

pub struct NoReplyMention;

impl Plugin for NoReplyMention {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn wants_request(&self, head: &RequestHead) -> bool {
        routes::is_message_send(head)
    }

    fn on_request(&mut self, _context: HookContext<'_>, request: &mut RestRequest) -> RequestFlow {
        let Some(body) = request.body.as_mut().and_then(Value::as_object_mut) else {
            return RequestFlow::Forward;
        };

        if !body.contains_key("message_reference") {
            return RequestFlow::Forward;
        }

        let mentions = body
            .entry("allowed_mentions")
            .or_insert_with(|| json!({ "parse": ["users", "roles", "everyone"] }));

        if let Some(mentions) = mentions.as_object_mut() {
            mentions.insert("replied_user".into(), Value::Bool(false));
        }

        RequestFlow::Forward
    }
}

#[cfg(test)]
mod tests {
    use http::Method;
    use vibecord_plugin_api::Session;

    use super::*;
    use crate::testing::{context, request};

    #[test]
    fn replies_stop_pinging() {
        let session = Session::default();
        let mut plain = request(
            Method::POST,
            "/api/v9/channels/1/messages",
            json!({ "content": "hi" }),
        );
        let mut reply = request(
            Method::POST,
            "/api/v9/channels/1/messages",
            json!({ "content": "hi", "message_reference": { "message_id": "2" } }),
        );
        let mut explicit = request(
            Method::POST,
            "/api/v9/channels/1/messages",
            json!({ "message_reference": { "message_id": "2" }, "allowed_mentions": { "parse": [], "replied_user": true } }),
        );

        NoReplyMention.on_request(context(&session), &mut plain);
        NoReplyMention.on_request(context(&session), &mut reply);
        NoReplyMention.on_request(context(&session), &mut explicit);

        assert!(plain.body.unwrap().get("allowed_mentions").is_none());
        assert_eq!(
            reply.body.unwrap()["allowed_mentions"],
            json!({ "parse": ["users", "roles", "everyone"], "replied_user": false })
        );
        assert_eq!(
            explicit.body.unwrap()["allowed_mentions"],
            json!({ "parse": [], "replied_user": false })
        );
    }
}
