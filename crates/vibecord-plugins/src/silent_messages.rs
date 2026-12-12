use serde_json::Value;
use vibecord_plugin_api::{
    HookContext, Plugin, PluginMeta, PluginSettings, RequestFlow, RequestHead, RestRequest,
    SettingKind, SettingSpec,
};

use crate::routes;

const SUPPRESS_NOTIFICATIONS: u64 = 1 << 12;
const FLAGS: &str = "flags";

static META: PluginMeta = PluginMeta {
    id: "silent-messages",
    name: "Silent Messages",
    description: "Sends every message silently, as @silent does, so it notifies nobody. Turn it on and off from the vibecord page like a toggle.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[],
    chat_commands: &[],
    settings: &[SettingSpec {
        key: "in_direct_messages",
        description: "Also send direct and group messages silently.",
        kind: SettingKind::Bool { default: true },
    }],
};

#[derive(Default)]
pub struct SilentMessages {
    in_direct_messages: bool,
}

impl Plugin for SilentMessages {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn configure(&mut self, settings: &PluginSettings) {
        self.in_direct_messages = settings.bool("in_direct_messages");
    }

    fn wants_request(&self, head: &RequestHead) -> bool {
        routes::is_message_send(head)
    }

    fn on_request(&mut self, context: HookContext<'_>, request: &mut RestRequest) -> RequestFlow {
        let in_guild = routes::channel_of(&request.head)
            .and_then(|channel| context.session.guild_of_channel(channel))
            .is_some();

        if !in_guild && !self.in_direct_messages {
            return RequestFlow::Forward;
        }

        let Some(body) = request.body.as_mut().and_then(Value::as_object_mut) else {
            return RequestFlow::Forward;
        };

        let flags = body.get(FLAGS).and_then(Value::as_u64).unwrap_or(0);

        body.insert(
            FLAGS.to_owned(),
            Value::from(flags | SUPPRESS_NOTIFICATIONS),
        );

        RequestFlow::Forward
    }
}

#[cfg(test)]
mod tests {
    use http::Method;
    use serde_json::json;
    use vibecord_plugin_api::{Session, Snowflake};

    use super::*;
    use crate::testing::{configured, context, request};

    fn sent(plugin: &mut SilentMessages, session: &Session, body: Value) -> Value {
        let mut send = request(Method::POST, "/api/v9/channels/5/messages", body);

        assert!(plugin.wants_request(&send.head));

        plugin.on_request(context(session), &mut send);

        send.body.unwrap()
    }

    #[test]
    fn every_send_is_silent_and_keeps_its_other_flags() {
        let session = Session::default();
        let mut plugin = configured(SilentMessages::default(), json!({}));

        assert_eq!(
            sent(&mut plugin, &session, json!({ "content": "hi" }))["flags"],
            json!(4096)
        );
        assert_eq!(
            sent(
                &mut plugin,
                &session,
                json!({ "content": "hi", "flags": 4 })
            )["flags"],
            json!(4100)
        );
        assert!(!plugin.wants_request(&crate::testing::head(
            Method::PATCH,
            "/api/v9/channels/5/messages/6"
        )));
    }

    #[test]
    fn direct_messages_can_stay_loud() {
        let mut session = Session::default();
        let mut plugin = configured(
            SilentMessages::default(),
            json!({ "in_direct_messages": false }),
        );

        assert!(
            sent(&mut plugin, &session, json!({ "content": "hi" }))
                .get("flags")
                .is_none()
        );

        session.channel_guilds.insert(Snowflake(5), Snowflake(9));

        assert_eq!(
            sent(&mut plugin, &session, json!({ "content": "hi" }))["flags"],
            json!(4096)
        );
    }
}
