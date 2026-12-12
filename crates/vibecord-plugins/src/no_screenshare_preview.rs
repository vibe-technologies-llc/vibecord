use http::Method;
use vibecord_plugin_api::{
    HookContext, Plugin, PluginMeta, RequestFlow, RequestHead, RestRequest, SyntheticResponse,
};

static META: PluginMeta = PluginMeta {
    id: "no-screenshare-preview",
    name: "No Screenshare Preview",
    description: "Keeps the client from uploading a thumbnail of your screen share, so others see no preview of it until they watch.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[],
    chat_commands: &[],
    settings: &[],
};

pub struct NoScreensharePreview;

impl Plugin for NoScreensharePreview {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn wants_request(&self, head: &RequestHead) -> bool {
        head.matches(&Method::POST, &["streams", "*", "preview"])
    }

    fn on_request(&mut self, _context: HookContext<'_>, _request: &mut RestRequest) -> RequestFlow {
        RequestFlow::Respond(SyntheticResponse::no_content())
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use vibecord_plugin_api::Session;

    use super::*;
    use crate::testing::{context, head, request};

    const PREVIEW: &str = "/api/v9/streams/guild:1:2:3/preview";

    #[test]
    fn preview_uploads_are_answered_and_downloads_pass() {
        let mut plugin = NoScreensharePreview;
        let session = Session::default();

        let flow = plugin.on_request(
            context(&session),
            &mut request(
                Method::POST,
                PREVIEW,
                json!({ "thumbnail": "data:image/jpeg;base64,AAAA" }),
            ),
        );

        assert!(plugin.wants_request(&head(Method::POST, PREVIEW)));
        assert!(!plugin.wants_request(&head(Method::GET, PREVIEW)));
        assert!(!plugin.wants_request(&head(Method::POST, "/api/v9/streams/guild:1:2:3")));
        assert_eq!(flow, RequestFlow::Respond(SyntheticResponse::no_content()));
    }
}
