use http::Method;
use serde_json::{Value, json};
use vibecord_plugin_api::{
    HookContext, Plugin, PluginMeta, PluginSettings, RequestFlow, RequestHead, RestRequest,
    SettingKind, SettingSpec, Snowflake,
};

const GREET_ROUTE: &[&str] = &["channels", "*", "greet"];
const STICKER_IDS: &str = "sticker_ids";

static META: PluginMeta = PluginMeta {
    id: "greet-sticker-picker",
    name: "Greet Sticker Picker",
    description: "Waves at new members with a sticker of your choice instead of Discord's default one.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[],
    chat_commands: &[],
    settings: &[SettingSpec {
        key: "sticker_id",
        description: "The sticker's id (View Raw on a message with it shows its id); empty keeps Discord's choice.",
        kind: SettingKind::Text { default: "" },
    }],
};

#[derive(Default)]
pub struct GreetStickerPicker {
    sticker: Option<Snowflake>,
}

impl Plugin for GreetStickerPicker {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn configure(&mut self, settings: &PluginSettings) {
        self.sticker = settings.text("sticker_id").trim().parse().ok();
    }

    fn wants_request(&self, head: &RequestHead) -> bool {
        self.sticker.is_some() && head.matches(&Method::POST, GREET_ROUTE)
    }

    fn on_request(&mut self, _context: HookContext<'_>, request: &mut RestRequest) -> RequestFlow {
        if let (Some(sticker), Some(body)) = (
            self.sticker,
            request.body.as_mut().and_then(Value::as_object_mut),
        ) && body.contains_key(STICKER_IDS)
        {
            body.insert(STICKER_IDS.to_owned(), json!([sticker.json()]));
        }

        RequestFlow::Forward
    }
}

#[cfg(test)]
mod tests {
    use vibecord_plugin_api::Session;

    use super::*;
    use crate::testing::{configured, context, head, request};

    #[test]
    fn the_greeting_carries_the_chosen_sticker() {
        let mut plugin = configured(
            GreetStickerPicker::default(),
            json!({ "sticker_id": " 816087792291282944 " }),
        );
        let session = Session::default();
        let mut greet = request(
            Method::POST,
            "/api/v9/channels/5/greet",
            json!({ "sticker_ids": ["749054660769218631"], "message_reference": { "message_id": "9" } }),
        );

        assert!(plugin.wants_request(&greet.head));

        plugin.on_request(context(&session), &mut greet);

        assert_eq!(
            greet.body,
            Some(
                json!({ "sticker_ids": ["816087792291282944"], "message_reference": { "message_id": "9" } })
            )
        );
        assert!(
            !configured(GreetStickerPicker::default(), json!({}))
                .wants_request(&head(Method::POST, "/api/v9/channels/5/greet"))
        );
    }
}
