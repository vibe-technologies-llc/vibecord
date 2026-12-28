use std::ops::Range;

use http::Method;
use serde_json::json;
use vibecord_control::known::better_gif_picker;
use vibecord_plugin_api::{
    HookContext, Plugin, PluginMeta, RequestHead, RestResponse, SettingSpec,
};

const SUCCESS: Range<u16> = 200..300;

static META: PluginMeta = PluginMeta {
    id: better_gif_picker::ID,
    name: "Better GIF Picker",
    description: "Opens the GIF picker on your favourites instead of the trending and category \
                  tiles, also when Discord refuses to send those tiles, and can keep it open after \
                  a GIF is sent. Works through the in-client layer (the gif-picker-favourites and \
                  gif-picker-keep-open hooks).",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[],
    chat_commands: &[],
    settings: &[SettingSpec::bool(
        better_gif_picker::KEEP_OPEN,
        "Open the GIF picker again right after a GIF from it is sent.",
        false,
    )],
};

fn is_front_page(head: &RequestHead) -> bool {
    head.matches(&Method::GET, &["gifs", "trending"])
}

fn front_page_with_only_favourites() -> RestResponse {
    RestResponse {
        status: 200,
        body: Some(json!({ "categories": [], "gifs": [] })),
    }
}

pub struct BetterGifPicker;

impl Plugin for BetterGifPicker {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn wants_response(&self, head: &RequestHead) -> bool {
        is_front_page(head)
    }

    fn on_response(
        &mut self,
        _context: HookContext<'_>,
        head: &RequestHead,
        response: &mut RestResponse,
    ) {
        if is_front_page(head) && !SUCCESS.contains(&response.status) {
            *response = front_page_with_only_favourites();
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::Value;
    use vibecord_plugin_api::Session;

    use super::*;
    use crate::testing::{context, head};

    fn answered(path: &str, status: u16, body: Value) -> RestResponse {
        let session = Session::default();
        let mut response = RestResponse {
            status,
            body: Some(body),
        };

        BetterGifPicker.on_response(context(&session), &head(Method::GET, path), &mut response);

        response
    }

    #[test]
    fn only_the_front_page_is_read() {
        let wants = |path| BetterGifPicker.wants_response(&head(Method::GET, path));

        assert!(wants("/api/v9/gifs/trending"));
        assert!(!wants("/api/v9/gifs/trending-gifs"));
        assert!(!wants("/api/v9/gifs/search"));
    }

    #[test]
    fn a_refused_front_page_still_gives_the_picker_its_favourites_tile() {
        let refusal = json!({ "message": "internal network error", "code": 40333 });

        let front_page = answered("/api/v9/gifs/trending", 403, refusal.clone());
        let search = answered("/api/v9/gifs/search", 403, refusal.clone());

        assert_eq!(front_page, front_page_with_only_favourites());
        assert_eq!(search.status, 403);
        assert_eq!(search.body, Some(refusal));
    }

    #[test]
    fn a_front_page_discord_sent_is_left_alone() {
        let tiles = json!({ "categories": [{ "name": "hi", "src": "a.mp4" }], "gifs": [] });

        let front_page = answered("/api/v9/gifs/trending", 200, tiles.clone());

        assert_eq!(front_page.status, 200);
        assert_eq!(front_page.body, Some(tiles));
    }
}
