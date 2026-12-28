use std::collections::HashSet;

use serde_json::Value;
use vibecord_plugin_api::{
    HookContext, Plugin, PluginMeta, PluginSettings, RequestFlow, RequestHead, RestRequest,
    SettingSpec, Snowflake,
};

use crate::{markdown, prose, routes};

const SIGNATURE: &str = "signature";
const SKIP_CHANNELS: &str = "skip_channels";
const AS_SUBTEXT: &str = "as_subtext";
const MESSAGE_LIMIT: usize = 2000;

static META: PluginMeta = PluginMeta {
    id: "signature",
    name: "Signature",
    description: "Adds your signature under every message you send.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[],
    chat_commands: &[],
    settings: &[
        SettingSpec::text(SIGNATURE, "The text added under your messages.", ""),
        SettingSpec::text(
            SKIP_CHANNELS,
            "Ids of channels to leave unsigned, separated by commas.",
            "",
        ),
        SettingSpec::bool(AS_SUBTEXT, "Write the signature as small subtext.", true),
    ],
};

#[derive(Default)]
pub struct Signature {
    footer: String,
    skip: HashSet<Snowflake>,
}

impl Signature {
    fn signed(&self, content: &str) -> Option<String> {
        if self.footer.is_empty() || content.trim().is_empty() || prose::is_command_like(content) {
            return None;
        }

        let signed = format!("{content}\n{}", self.footer);

        (signed.chars().count() <= MESSAGE_LIMIT).then_some(signed)
    }
}

impl Plugin for Signature {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn configure(&mut self, settings: &PluginSettings) {
        let signature = settings.text(SIGNATURE).trim();

        self.footer = if settings.bool(AS_SUBTEXT) {
            markdown::subtext(signature)
        } else {
            signature.to_owned()
        };
        self.skip = settings
            .text(SKIP_CHANNELS)
            .split(',')
            .filter_map(|id| id.trim().parse().ok())
            .collect();
    }

    fn wants_request(&self, head: &RequestHead) -> bool {
        !self.footer.is_empty() && routes::is_message_send(head)
    }

    fn on_request(&mut self, _context: HookContext<'_>, request: &mut RestRequest) -> RequestFlow {
        if routes::channel_of(&request.head).is_some_and(|channel| self.skip.contains(&channel)) {
            return RequestFlow::Forward;
        }

        let content = request
            .body
            .as_mut()
            .and_then(|body| body.get_mut("content"));

        if let Some(Value::String(text)) = content
            && let Some(signed) = self.signed(text)
        {
            *text = signed;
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
    use crate::testing::{configured, context, head, request};

    fn sent(plugin: &mut Signature, channel: u64, content: &str) -> String {
        let session = Session::default();
        let mut send = request(
            Method::POST,
            &format!("/api/v9/channels/{channel}/messages"),
            json!({ "content": content }),
        );

        plugin.on_request(context(&session), &mut send);

        send.body.unwrap()["content"].as_str().unwrap().to_owned()
    }

    #[test]
    fn the_signature_goes_under_the_message() {
        let mut small = configured(Signature::default(), json!({ "signature": " me " }));
        let mut plain = configured(
            Signature::default(),
            json!({ "signature": "me", "as_subtext": false }),
        );

        assert_eq!(sent(&mut small, 1, "hi"), "hi\n-# me");
        assert_eq!(sent(&mut plain, 1, "hi"), "hi\nme");
    }

    #[test]
    fn skipped_channels_empty_commands_and_long_messages_stay() {
        let mut plugin = configured(
            Signature::default(),
            json!({ "signature": "me", "skip_channels": "7, nonsense,8" }),
        );
        let long = "x".repeat(1995);

        assert_eq!(sent(&mut plugin, 7, "hi"), "hi");
        assert_eq!(sent(&mut plugin, 8, "hi"), "hi");
        assert_eq!(sent(&mut plugin, 1, ""), "");
        assert_eq!(sent(&mut plugin, 1, "!play"), "!play");
        assert_eq!(sent(&mut plugin, 1, &long), long);
        assert_eq!(sent(&mut plugin, 1, &long[1..]).chars().count(), 2000);
    }

    #[test]
    fn nothing_is_wanted_without_a_signature() {
        let plugin = configured(Signature::default(), json!({}));

        assert!(!plugin.wants_request(&head(Method::POST, "/api/v9/channels/1/messages")));
    }
}
