use std::collections::BTreeSet;

use http::Method;
use serde_json::Value;
use vibecord_plugin_api::{
    Dispatch, DispatchFlow, Fetch, Fetched, HookContext, Plugin, PluginMeta, RequestFlow,
    RequestHead, RestRequest, RestResponse, Snowflake, SyntheticResponse,
};

use crate::{bounded::Bounded, emoji, encoding, routes, typed_send};

const REACT_TAG: &str = "react";
const MAX_CHANNELS: usize = 200;
const MAX_MESSAGES: usize = 100;
const ZERO_WIDTH_JOINER: char = '\u{200d}';
const KEYCAP: char = '\u{20e3}';

static META: PluginMeta = PluginMeta {
    id: "plus-reacts",
    name: "Plus Reacts",
    description: "Send +:emoji: to react to the last message instead of posting it; each extra + reacts one message further up.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[],
    chat_commands: &[],
    settings: &[],
};

pub struct PlusReacts {
    seen: Bounded<Snowflake, BTreeSet<Snowflake>>,
}

impl Default for PlusReacts {
    fn default() -> Self {
        Self {
            seen: Bounded::new(MAX_CHANNELS),
        }
    }
}

fn is_pictograph(c: char) -> bool {
    matches!(
        u32::from(c),
        0xa9 | 0xae
            | 0x203c
            | 0x2049
            | 0x2122
            | 0x2139
            | 0x2194..=0x21aa
            | 0x2300..=0x23ff
            | 0x24c2
            | 0x25aa..=0x27bf
            | 0x2934..=0x2935
            | 0x2b00..=0x2bff
            | 0x3030
            | 0x303d
            | 0x3297
            | 0x3299
            | 0x1f000..=0x1faff
    )
}

fn is_modifier(c: char) -> bool {
    matches!(
        u32::from(c),
        0xfe0f | 0x20e3 | 0x1f3fb..=0x1f3ff | 0xe0020..=0xe007f
    )
}

fn is_regional_indicator(c: char) -> bool {
    matches!(u32::from(c), 0x1f1e6..=0x1f1ff)
}

fn is_keycap(text: &str) -> bool {
    let mut letters = text.chars();

    letters
        .next()
        .is_some_and(|first| first.is_ascii_digit() || matches!(first, '#' | '*'))
        && text.ends_with(KEYCAP)
        && letters.all(is_modifier)
}

fn is_one_unicode_emoji(text: &str) -> bool {
    if is_keycap(text) {
        return true;
    }

    if text.chars().all(is_regional_indicator) {
        return text.chars().count() == 2;
    }

    let mut joined = true;
    let mut bases = 0;

    for c in text.chars() {
        match c {
            ZERO_WIDTH_JOINER if !joined && bases > 0 => joined = true,
            _ if is_modifier(c) && !joined => {}

            _ if is_pictograph(c) && !is_modifier(c) && joined => {
                joined = false;
                bases += 1;
            }

            _ => return false,
        }
    }

    bases > 0 && !joined
}

fn reaction_of(text: &str) -> Option<String> {
    if let Some(tag) = text
        .strip_prefix('<')
        .and_then(|rest| rest.strip_suffix('>'))
    {
        return emoji::parse_tag(tag).map(|emoji| format!("{}:{}", emoji.name, emoji.id));
    }

    if let Some(shortcode) = text
        .strip_prefix(':')
        .and_then(|rest| rest.strip_suffix(':'))
    {
        return emojis::get_by_shortcode(shortcode).map(|emoji| emoji.as_str().to_owned());
    }

    is_one_unicode_emoji(text).then(|| text.to_owned())
}

fn plus_reaction(content: &str) -> Option<(usize, String)> {
    let content = content.trim();
    let rest = content.trim_start_matches('+');

    let back = content.len() - rest.len();

    if back == 0 {
        return None;
    }

    Some((back, reaction_of(rest.trim_start())?))
}

impl PlusReacts {
    fn see(&mut self, message: &Value) {
        if typed_send::is_ephemeral(message) {
            return;
        }

        let Some(channel) = Snowflake::field(message, "channel_id") else {
            return;
        };
        let Some(id) = Snowflake::field(message, "id") else {
            return;
        };

        if !self.seen.contains(&channel) {
            self.seen.insert(channel, BTreeSet::new());
        }

        if let Some(messages) = self.seen.get_mut(&channel) {
            messages.insert(id);

            while messages.len() > MAX_MESSAGES {
                messages.pop_first();
            }
        }
    }

    fn forget(&mut self, channel: Option<Snowflake>, message: Option<Snowflake>) {
        if let Some(messages) = channel.and_then(|channel| self.seen.get_mut(&channel))
            && let Some(message) = message
        {
            messages.remove(&message);
        }
    }

    fn reaction_for(&self, request: &RestRequest) -> Option<Fetch> {
        if request.body.as_ref()?.get("message_reference").is_some() {
            return None;
        }

        let channel = routes::channel_of(&request.head)?;
        let (back, reaction) = plus_reaction(typed_send::text_only(request)?)?;

        let message = self.seen.get(&channel)?.iter().rev().nth(back - 1)?;

        Some(
            Fetch::discord(
                Method::PUT,
                format!(
                    "/channels/{channel}/messages/{message}/reactions/{}/@me",
                    encoding::percent_encode(&reaction)
                ),
            )
            .tagged(REACT_TAG),
        )
    }
}

impl Plugin for PlusReacts {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn wants_dispatch(&self, name: &str) -> bool {
        matches!(
            name,
            "READY" | "MESSAGE_CREATE" | "MESSAGE_DELETE" | "MESSAGE_DELETE_BULK"
        )
    }

    fn on_dispatch(&mut self, _context: HookContext<'_>, event: &mut Dispatch) -> DispatchFlow {
        let data = &event.data;
        let channel = Snowflake::field(data, "channel_id");

        match event.name.as_str() {
            "READY" => self.seen.clear(),
            "MESSAGE_CREATE" => self.see(data),
            "MESSAGE_DELETE" => self.forget(channel, Snowflake::field(data, "id")),

            _ => {
                for id in data
                    .get("ids")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                {
                    self.forget(channel, id.as_str().and_then(|id| id.parse().ok()));
                }
            }
        }

        DispatchFlow::Forward
    }

    fn wants_response(&self, head: &RequestHead) -> bool {
        routes::is_message_list(head)
    }

    fn on_response(
        &mut self,
        _context: HookContext<'_>,
        _head: &RequestHead,
        response: &mut RestResponse,
    ) {
        if let Some(Value::Array(page)) = response.body.as_ref() {
            for message in page {
                self.see(message);
            }
        }
    }

    fn wants_request(&self, head: &RequestHead) -> bool {
        !self.seen.is_empty() && routes::is_message_send(head)
    }

    fn on_request(&mut self, _context: HookContext<'_>, request: &mut RestRequest) -> RequestFlow {
        match self.reaction_for(request) {
            Some(reaction) => RequestFlow::Fetch(vec![reaction]),
            None => RequestFlow::Forward,
        }
    }

    fn on_request_fetched(
        &mut self,
        _context: HookContext<'_>,
        _request: &mut RestRequest,
        fetched: &[Fetched],
    ) -> RequestFlow {
        if typed_send::succeeded(fetched, REACT_TAG) {
            RequestFlow::Respond(SyntheticResponse::no_content())
        } else {
            RequestFlow::Forward
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use vibecord_plugin_api::{FetchTarget, Session};

    use super::*;
    use crate::testing::{context, fetched, head, request};

    fn event(plugin: &mut PlusReacts, name: &str, data: Value) {
        let session = Session::default();

        assert!(plugin.wants_dispatch(name));

        plugin.on_dispatch(context(&session), &mut Dispatch::new(name, None, data));
    }

    fn page(plugin: &mut PlusReacts, ids: &[&str]) {
        let session = Session::default();
        let messages: Vec<_> = ids
            .iter()
            .map(|id| json!({ "id": id, "channel_id": "5" }))
            .collect();

        plugin.on_response(
            context(&session),
            &head(Method::GET, "/api/v9/channels/5/messages"),
            &mut RestResponse {
                status: 200,
                body: Some(Value::Array(messages)),
            },
        );
    }

    fn send(plugin: &mut PlusReacts, body: Value) -> RequestFlow {
        let session = Session::default();
        let mut send = request(Method::POST, "/api/v9/channels/5/messages", body);

        plugin.on_request(context(&session), &mut send)
    }

    fn reacted(plugin: &mut PlusReacts, content: &str) -> Option<String> {
        match send(plugin, json!({ "content": content })) {
            RequestFlow::Fetch(fetches) => match &fetches[0].target {
                FetchTarget::Discord { route } => {
                    assert_eq!(fetches[0].method, Method::PUT);

                    Some(route.clone())
                }

                _ => None,
            },

            _ => None,
        }
    }

    fn route(message: u64, reaction: &str) -> Option<String> {
        Some(format!(
            "/channels/5/messages/{message}/reactions/{reaction}/@me"
        ))
    }

    #[test]
    fn pluses_count_messages_from_the_bottom() {
        let mut plugin = PlusReacts::default();

        page(&mut plugin, &["30", "20", "10"]);
        event(
            &mut plugin,
            "MESSAGE_CREATE",
            json!({ "id": "40", "channel_id": "5" }),
        );

        assert_eq!(reacted(&mut plugin, "+🔥"), route(40, "%F0%9F%94%A5"));
        assert_eq!(reacted(&mut plugin, "++🔥"), route(30, "%F0%9F%94%A5"));
        assert_eq!(reacted(&mut plugin, "+ <a:spin:9>"), route(40, "spin%3A9"));

        event(
            &mut plugin,
            "MESSAGE_DELETE",
            json!({ "id": "40", "channel_id": "5" }),
        );
        event(
            &mut plugin,
            "MESSAGE_DELETE_BULK",
            json!({ "ids": ["30"], "channel_id": "5" }),
        );

        assert_eq!(reacted(&mut plugin, "+<:ok:8>"), route(20, "ok%3A8"));
        assert_eq!(reacted(&mut plugin, "+++<:ok:8>"), None);
    }

    #[test]
    fn one_emoji_means_one_emoji() {
        for emoji in ["🔥", "👍🏽", "❤️", "👨‍👩‍👧", "🇵🇱", "1️⃣", "🏳️‍🌈", "⭐"]
        {
            assert!(is_one_unicode_emoji(emoji), "{emoji}");
        }

        for text in ["", "a", "1", "🔥🔥", "🇵🇱🇩🇪", "🔥 ", "👨‍", "️", ":fire:"]
        {
            assert!(!is_one_unicode_emoji(text), "{text:?}");
        }
    }

    #[test]
    fn anything_else_is_sent_as_typed() {
        let mut plugin = PlusReacts::default();

        assert!(!plugin.wants_request(&head(Method::POST, "/api/v9/channels/5/messages")));

        page(&mut plugin, &["10"]);

        for content in [
            "🔥",
            "+1",
            "+🔥 nice",
            "+:blobcat_of_mine:",
            "+",
            "++<:bad>",
            "nice +🔥",
        ] {
            assert_eq!(
                send(&mut plugin, json!({ "content": content })),
                RequestFlow::Forward
            );
        }

        for body in [
            json!({ "content": "+🔥", "message_reference": { "message_id": "10" } }),
            json!({ "content": "+🔥", "sticker_ids": ["1"] }),
        ] {
            assert_eq!(send(&mut plugin, body), RequestFlow::Forward);
        }
    }

    #[test]
    fn the_send_is_swallowed_only_when_the_reaction_lands() {
        let session = Session::default();
        let mut plugin = PlusReacts::default();
        let mut send = request(
            Method::POST,
            "/api/v9/channels/5/messages",
            json!({ "content": "+🔥" }),
        );

        page(&mut plugin, &["10"]);

        let RequestFlow::Fetch(fetches) = plugin.on_request(context(&session), &mut send) else {
            panic!("expected a reaction");
        };

        for (status, expected) in [
            (204, RequestFlow::Respond(SyntheticResponse::no_content())),
            (403, RequestFlow::Forward),
        ] {
            let fetched = fetched(fetches[0].clone(), status);

            assert_eq!(
                plugin.on_request_fetched(context(&session), &mut send, &[fetched]),
                expected
            );
        }
    }

    #[test]
    fn literal_shortcodes_resolve_and_custom_names_do_not() {
        assert_eq!(plus_reaction("++:fire:"), Some((2, "🔥".to_owned())));
        assert_eq!(plus_reaction("+:blobcat_of_mine:"), None);
        assert_eq!(plus_reaction("+::"), None);
    }
}
