use serde_json::Value;
use vibecord_plugin_api::{HookContext, Plugin, PluginMeta, RequestFlow, RequestHead, RestRequest};

use crate::{prose, routes};

static META: PluginMeta = PluginMeta {
    id: "write-upper-case",
    name: "Write Upper Case",
    description: "Capitalises the first letter of each sentence in the messages you send. Code and links stay as typed.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[],
    chat_commands: &[],
    settings: &[],
};

pub struct WriteUpperCase;

impl Plugin for WriteUpperCase {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn wants_request(&self, head: &RequestHead) -> bool {
        routes::is_message_send(head)
    }

    fn on_request(&mut self, _context: HookContext<'_>, request: &mut RestRequest) -> RequestFlow {
        let content = request
            .body
            .as_mut()
            .and_then(|body| body.get_mut("content"));

        if let Some(Value::String(text)) = content
            && let Some(capitalised) = prose::capitalised(text)
        {
            *text = capitalised;
        }

        RequestFlow::Forward
    }
}

#[cfg(test)]
mod tests {
    use http::Method;
    use serde_json::json;
    use vibecord_plugin_api::Session;

    use super::*;
    use crate::testing::{context, head, request};

    fn sent(content: &str) -> Value {
        let session = Session::default();
        let mut send = request(
            Method::POST,
            "/api/v9/channels/1/messages",
            json!({ "content": content }),
        );

        WriteUpperCase.on_request(context(&session), &mut send);

        send.body.unwrap()["content"].clone()
    }

    #[test]
    fn each_sentence_starts_with_a_capital() {
        assert_eq!(sent("hi. ok"), json!("Hi. Ok"));
        assert_eq!(sent("dont"), json!("Dont"));
        assert_eq!(sent("!hi"), json!("!hi"));
        assert_eq!(sent("```\nhi. ok\n```"), json!("```\nhi. ok\n```"));
        assert!(
            !WriteUpperCase.wants_request(&head(Method::PATCH, "/api/v9/channels/1/messages/2"))
        );
    }
}
