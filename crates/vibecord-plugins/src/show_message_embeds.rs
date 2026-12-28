use std::collections::HashSet;

use http::Method;
use serde_json::{Value, json};
use vibecord_plugin_api::{
    CommandReply, Dispatch, DispatchFlow, Fetch, Fetched, HookContext, Invocation, MessageCommand,
    MessageInvocation, Plugin, PluginMeta, RequestHead, RestResponse, Snowflake,
};

use crate::{bounded::Bounded, links::links_in, refusal, routes, target};

const SHOW_EMBEDS: &str = "Show Embeds";
const UNFURL_TAG: &str = "unfurl";
const MAX_LINKS: usize = 5;
const REMEMBERED: usize = 200;
const SUPPRESS_EMBEDS: u64 = 1 << 2;

static META: PluginMeta = PluginMeta {
    id: "show-message-embeds",
    name: "Show Message Embeds",
    description: "Adds Show Embeds to the Apps menu: asks Discord for previews of a message's links and shows them to you only.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[MessageCommand {
        name: SHOW_EMBEDS,
        description: "Adds previews for the message's links.",
        icon: None,
    }],
    chat_commands: &[],
    settings: &[],
};

pub struct ShowMessageEmbeds {
    shown: Bounded<Snowflake, Vec<Value>>,
}

impl Default for ShowMessageEmbeds {
    fn default() -> Self {
        Self {
            shown: Bounded::new(REMEMBERED),
        }
    }
}

fn embed_urls(message: &Value) -> HashSet<&str> {
    message
        .get("embeds")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|embed| embed.get("url").and_then(Value::as_str))
        .collect()
}

fn wanted(message: &Value) -> Vec<&str> {
    let content = message
        .get("content")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let present = embed_urls(message);
    let mut seen = HashSet::new();

    links_in(content)
        .filter(|link| !present.contains(link) && seen.insert(*link))
        .take(MAX_LINKS)
        .collect()
}

fn suppressed(message: &Value) -> bool {
    message
        .get("flags")
        .and_then(Value::as_u64)
        .is_some_and(|flags| flags & SUPPRESS_EMBEDS != 0)
}

impl ShowMessageEmbeds {
    fn decorate(&self, message: &mut Value) {
        let Some(shown) = Snowflake::field(message, "id").and_then(|id| self.shown.get(&id)) else {
            return;
        };

        if suppressed(message) {
            return;
        }

        let present = embed_urls(message);
        let missing: Vec<Value> = shown
            .iter()
            .filter(|embed| {
                embed
                    .get("url")
                    .and_then(Value::as_str)
                    .is_none_or(|url| !present.contains(url))
            })
            .cloned()
            .collect();

        if let Some(embeds) = message.get_mut("embeds").and_then(Value::as_array_mut) {
            embeds.extend(missing);
        }
    }
}

impl Plugin for ShowMessageEmbeds {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn wants_dispatch(&self, name: &str) -> bool {
        !self.shown.is_empty() && matches!(name, "MESSAGE_CREATE" | "MESSAGE_UPDATE")
    }

    fn on_dispatch(&mut self, _context: HookContext<'_>, event: &mut Dispatch) -> DispatchFlow {
        self.decorate(&mut event.data);

        DispatchFlow::Forward
    }

    fn wants_response(&self, head: &RequestHead) -> bool {
        !self.shown.is_empty() && routes::is_message_list(head)
    }

    fn on_response(
        &mut self,
        _context: HookContext<'_>,
        _head: &RequestHead,
        response: &mut RestResponse,
    ) {
        let Some(Value::Array(page)) = response.body.as_mut() else {
            return;
        };

        for message in page {
            self.decorate(message);
        }
    }

    fn on_message_command(
        &mut self,
        _context: HookContext<'_>,
        invocation: &MessageInvocation<'_>,
    ) -> CommandReply {
        let Some(message) = invocation.message else {
            return CommandReply::text(target::UNAVAILABLE);
        };

        if suppressed(message) {
            return CommandReply::text("This message's embeds were suppressed.");
        }

        let links = wanted(message);

        if links.is_empty() {
            return CommandReply::text("Every link here already has a preview, or there is none.");
        }

        CommandReply::fetching_quietly(vec![
            Fetch::discord(Method::POST, "/unfurler/embed-urls")
                .json(json!({ "urls": links }))
                .tagged(UNFURL_TAG),
        ])
    }

    fn on_fetched(
        &mut self,
        _context: HookContext<'_>,
        invocation: Invocation<'_>,
        fetched: &[Fetched],
    ) -> CommandReply {
        let (Invocation::Message(invocation), Some(answer)) =
            (invocation, Fetched::tagged(fetched, UNFURL_TAG))
        else {
            return CommandReply::default();
        };
        let Some(message) = invocation.message else {
            return CommandReply::text(target::UNAVAILABLE);
        };

        if let Some(problem) = refusal::of(answer) {
            return CommandReply::text(format!("Discord could not preview the links: {problem}."));
        }

        let embeds: Vec<Value> = answer
            .success_json()
            .and_then(|body| body.get("embeds")?.as_array().cloned())
            .unwrap_or_default()
            .into_iter()
            .filter(Value::is_object)
            .collect();

        if embeds.is_empty() {
            return CommandReply::text("Discord has no preview for these links.");
        }

        self.shown.insert(invocation.message_id, embeds);

        CommandReply::quiet().redrawing(message.clone())
    }
}

#[cfg(test)]
mod tests {
    use vibecord_plugin_api::{FetchResponse, Session};

    use super::*;
    use crate::testing::{context, head};

    fn message() -> Value {
        json!({
            "id": "9",
            "content": "<https://a.example/1> https://b.example/2 https://b.example/2 https://c.example",
            "embeds": [{ "url": "https://c.example" }],
        })
    }

    fn invocation(message: &Value) -> MessageInvocation<'_> {
        MessageInvocation {
            command: SHOW_EMBEDS,
            message_id: Snowflake(9),
            channel_id: Snowflake(5),
            guild_id: None,
            message: Some(message),
        }
    }

    fn unfurled(plugin: &mut ShowMessageEmbeds, status: u16, body: Value) -> CommandReply {
        let session = Session::default();
        let message = message();

        let asked = plugin.on_message_command(context(&session), &invocation(&message));

        plugin.on_fetched(
            context(&session),
            Invocation::Message(invocation(&message)),
            &[Fetched {
                fetch: asked.fetches[0].clone(),
                result: Ok(FetchResponse {
                    status,
                    content_type: None,
                    body: body.to_string().into_bytes(),
                }),
            }],
        )
    }

    #[test]
    fn links_without_an_embed_are_asked_for_and_drawn_once() {
        let mut plugin = ShowMessageEmbeds::default();
        let session = Session::default();

        assert_eq!(
            wanted(&message()),
            vec!["https://a.example/1", "https://b.example/2"]
        );
        assert!(!plugin.wants_dispatch("MESSAGE_UPDATE"));

        let reply = unfurled(
            &mut plugin,
            200,
            json!({ "embeds": [{ "url": "https://a.example/1" }] }),
        );

        assert!(reply.quiet);
        assert_eq!(reply.redraws.len(), 1);

        let mut event = reply.redraws[0].clone();

        plugin.on_dispatch(context(&session), &mut event);
        plugin.on_dispatch(context(&session), &mut event);

        assert_eq!(
            event.data["embeds"],
            json!([{ "url": "https://c.example" }, { "url": "https://a.example/1" }])
        );

        let mut page = RestResponse {
            status: 200,
            body: Some(json!([message()])),
        };
        let listing = head(Method::GET, "/api/v9/channels/5/messages");

        plugin.on_response(context(&session), &listing, &mut page);

        assert_eq!(
            page.body.unwrap()[0]["embeds"].as_array().map(Vec::len),
            Some(2)
        );
    }

    #[test]
    fn nothing_is_drawn_without_a_preview() {
        let mut plugin = ShowMessageEmbeds::default();

        assert!(
            unfurled(&mut plugin, 200, json!({ "embeds": [] }))
                .redraws
                .is_empty()
        );
        assert!(
            unfurled(&mut plugin, 403, json!({ "message": "Nope" }))
                .content
                .contains("Nope")
        );
        assert!(!plugin.wants_dispatch("MESSAGE_CREATE"));
    }
}
