use std::collections::HashSet;

use serde_json::{Value, json};
use vibecord_plugin_api::{
    CommandReply, Dispatch, DispatchFlow, HookContext, MessageCommand, MessageInvocation, Plugin,
    PluginMeta, PluginSettings, RequestHead, RestResponse, SettingSpec, Snowflake,
};

use crate::{carriers, markdown, routes, target, terms};

const STICKERS: &str = "stickers";
const STICKER_IDS: &str = "Sticker IDs";
const PLACEHOLDER: &str = "sticker hidden";
const LISTS: &[&str] = &["sticker_items", "stickers"];

static META: PluginMeta = PluginMeta {
    id: "sticker-blocker",
    name: "Sticker Blocker",
    description: "Hides stickers you list. Use Sticker IDs in the Apps menu to find their ids.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[MessageCommand {
        name: STICKER_IDS,
        description: "Lists the ids of the message's stickers.",
        icon: None,
    }],
    chat_commands: &[],
    settings: &[SettingSpec::text(
        STICKERS,
        "Ids of the stickers to hide, separated by commas.",
        "",
    )],
};

#[derive(Default)]
pub struct StickerBlocker {
    stickers: HashSet<Snowflake>,
}

fn is_empty(body: &Value) -> bool {
    body.get("content").and_then(Value::as_str) == Some("")
        && ["embeds", "attachments", "sticker_items"]
            .iter()
            .all(|field| {
                body.get(*field)
                    .and_then(Value::as_array)
                    .is_none_or(Vec::is_empty)
            })
}

impl StickerBlocker {
    fn block(&self, message: &mut Value) {
        carriers::each_body(message, &mut |body| {
            let mut removed = false;

            for list in LISTS {
                if let Some(items) = body.get_mut(*list).and_then(Value::as_array_mut) {
                    let before = items.len();

                    items.retain(|item| {
                        !Snowflake::field(item, "id").is_some_and(|id| self.stickers.contains(&id))
                    });
                    removed |= items.len() != before;
                }
            }

            if removed && is_empty(body) {
                body["content"] = json!(markdown::subtext(PLACEHOLDER));
            }
        });
    }
}

fn listing(message: &Value) -> String {
    let lines: Vec<String> = message
        .get("sticker_items")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|sticker| {
            let id = Snowflake::field(sticker, "id")?;
            let name = sticker.get("name").and_then(Value::as_str).unwrap_or("?");

            Some(format!("`{id}` {name}"))
        })
        .collect();

    if lines.is_empty() {
        "This message has no stickers.".to_owned()
    } else {
        lines.join("\n")
    }
}

impl Plugin for StickerBlocker {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn configure(&mut self, settings: &PluginSettings) {
        self.stickers = terms::ids(settings.text(STICKERS));
    }

    fn wants_dispatch(&self, name: &str) -> bool {
        !self.stickers.is_empty() && carriers::is_message_event(name)
    }

    fn on_dispatch(&mut self, _context: HookContext<'_>, event: &mut Dispatch) -> DispatchFlow {
        self.block(&mut event.data);

        DispatchFlow::Forward
    }

    fn wants_response(&self, head: &RequestHead) -> bool {
        !self.stickers.is_empty() && routes::is_message_list(head)
    }

    fn on_response(
        &mut self,
        _context: HookContext<'_>,
        _head: &RequestHead,
        response: &mut RestResponse,
    ) {
        for message in carriers::page_messages(response) {
            self.block(message);
        }
    }

    fn on_message_command(
        &mut self,
        _context: HookContext<'_>,
        invocation: &MessageInvocation<'_>,
    ) -> CommandReply {
        CommandReply::text(
            invocation
                .message
                .map_or_else(|| target::UNAVAILABLE.to_owned(), listing),
        )
    }
}

#[cfg(test)]
mod tests {
    use http::Method;
    use vibecord_plugin_api::Session;

    use super::*;
    use crate::testing::{configured, context, head};

    fn plugin() -> StickerBlocker {
        configured(StickerBlocker::default(), json!({ "stickers": "5" }))
    }

    fn run(plugin: &mut StickerBlocker, data: Value) -> Value {
        let session = Session::default();
        let mut event = Dispatch::new("MESSAGE_CREATE", Some(1), data);

        plugin.on_dispatch(context(&session), &mut event);

        event.data
    }

    fn message(content: &str, stickers: &[&str]) -> Value {
        let items: Vec<Value> = stickers
            .iter()
            .map(|id| json!({ "id": id, "name": "s" }))
            .collect();

        json!({ "content": content, "embeds": [], "attachments": [], "sticker_items": items })
    }

    #[test]
    fn listed_stickers_go_and_an_emptied_message_says_so() {
        let mut plugin = plugin();

        let only = run(&mut plugin, message("", &["5"]));
        let mixed = run(&mut plugin, message("", &["5", "6"]));
        let text = run(&mut plugin, message("hi", &["5"]));

        assert_eq!(only["content"], "-# sticker hidden");
        assert_eq!(only["sticker_items"], json!([]));
        assert_eq!(mixed, message("", &["6"]));
        assert_eq!(text, message("hi", &[]));
        assert_eq!(run(&mut plugin, only.clone()), only);
        assert_eq!(run(&mut plugin, message("", &["6"])), message("", &["6"]));
        assert_eq!(
            run(&mut plugin, json!({ "sticker_items": 1 })),
            json!({ "sticker_items": 1 })
        );
    }

    #[test]
    fn pages_are_filtered_and_the_menu_lists_ids() {
        let mut plugin = plugin();
        let session = Session::default();
        let mut response = RestResponse {
            status: 200,
            body: Some(json!([message("", &["5"])])),
        };

        plugin.on_response(
            context(&session),
            &head(Method::GET, "/api/v9/channels/1/messages"),
            &mut response,
        );

        assert_eq!(response.body.unwrap()[0]["content"], "-# sticker hidden");
        assert_eq!(listing(&message("", &["5"])), "`5` s");
        assert_eq!(listing(&json!({})), "This message has no stickers.");
    }
}
