use std::collections::HashMap;

use http::Method;
use serde_json::Value;
use vibecord_plugin_api::{
    Dispatch, DispatchFlow, Effect, Fetch, Fetched, HookContext, Plugin, PluginMeta, RequestHead,
    RestResponse, Snowflake, Timestamp,
};

use crate::{background, bounded::Bounded, routes};

const REPLY: u64 = 19;
const DEFAULT_REFERENCE: u64 = 0;
const REMEMBERED: usize = 500;
const MAX_FETCHES_PER_PAGE: usize = 10;

static META: PluginMeta = PluginMeta {
    id: "valid-reply",
    name: "Valid Reply",
    description: "Loads the message a reply points to when Discord sent the reply without it, instead of showing that it could not be loaded.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[],
    chat_commands: &[],
    settings: &[],
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Reference {
    channel: Snowflake,
    message: Snowflake,
}

impl Reference {
    fn unloaded(message: &Value) -> Option<Self> {
        let reference = message.get("message_reference")?;
        let is_reply = message.get("type").and_then(Value::as_u64) == Some(REPLY);
        let plain = reference
            .get("type")
            .and_then(Value::as_u64)
            .is_none_or(|kind| kind == DEFAULT_REFERENCE);

        if !is_reply || !plain || message.get("referenced_message").is_some() {
            return None;
        }

        Some(Self {
            channel: Snowflake::field(reference, "channel_id")
                .or_else(|| Snowflake::field(message, "channel_id"))?,
            message: Snowflake::field(reference, "message_id")?,
        })
    }

    fn fetch(self) -> Fetch {
        Fetch::discord(
            Method::GET,
            format!(
                "/channels/{}/messages?around={}&limit=1",
                self.channel, self.message
            ),
        )
        .tagged(self.message.to_string())
    }
}

#[derive(Clone, Debug, PartialEq)]
enum Resolution {
    Found(Value),
    Deleted,
    Unavailable,
}

impl Resolution {
    fn fill(&self, message: &mut Value) {
        let referenced = match self {
            Self::Found(referenced) => referenced.clone(),
            Self::Deleted => Value::Null,
            Self::Unavailable => return,
        };

        if let Some(message) = message.as_object_mut() {
            message.insert("referenced_message".into(), referenced);
        }
    }
}

pub struct ValidReply {
    waiting: Bounded<Snowflake, (Reference, Value)>,
    resolved: Bounded<Snowflake, Resolution>,
    requested: HashMap<Snowflake, Timestamp>,
    effects: Vec<Effect>,
}

impl Default for ValidReply {
    fn default() -> Self {
        Self {
            waiting: Bounded::new(REMEMBERED),
            resolved: Bounded::new(REMEMBERED),
            requested: HashMap::new(),
            effects: Vec::new(),
        }
    }
}

impl ValidReply {
    fn look_at(&mut self, message: &mut Value, budget: &mut usize, now: Timestamp) -> Vec<Fetch> {
        let Some(reference) = Reference::unloaded(message) else {
            return Vec::new();
        };

        if let Some(resolution) = self.resolved.get(&reference.message) {
            resolution.fill(message);
            return Vec::new();
        }

        let Some(id) = Snowflake::field(message, "id") else {
            return Vec::new();
        };

        self.waiting.insert(id, (reference, message.clone()));
        self.requested
            .retain(|_, since| background::in_flight(*since, now));

        if *budget == 0 || self.requested.contains_key(&reference.message) {
            return Vec::new();
        }

        *budget -= 1;
        self.requested.insert(reference.message, now);

        vec![reference.fetch()]
    }

    fn resolve(&mut self, fetched: &Fetched) -> Option<Snowflake> {
        let referenced: Snowflake = fetched.fetch.tag.parse().ok()?;

        self.requested.remove(&referenced);

        if background::retry_later(fetched) {
            return None;
        }

        let page = fetched
            .response()
            .filter(|response| response.is_success())
            .and_then(|response| response.json());
        let resolution = match page {
            Some(Value::Array(messages)) => messages
                .into_iter()
                .find(|message| Snowflake::field(message, "id") == Some(referenced))
                .map_or(Resolution::Deleted, Resolution::Found),
            _ => Resolution::Unavailable,
        };

        self.resolved.insert(referenced, resolution);

        Some(referenced)
    }
}

impl Plugin for ValidReply {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn take_effects(&mut self) -> Vec<Effect> {
        std::mem::take(&mut self.effects)
    }

    fn wants_dispatch(&self, name: &str) -> bool {
        matches!(name, "MESSAGE_CREATE" | "MESSAGE_UPDATE")
    }

    fn on_dispatch(&mut self, context: HookContext<'_>, event: &mut Dispatch) -> DispatchFlow {
        let mut budget = 1;

        let fetches = self.look_at(&mut event.data, &mut budget, context.now);

        background::queue(&mut self.effects, fetches);

        DispatchFlow::Forward
    }

    fn wants_response(&self, head: &RequestHead) -> bool {
        routes::is_message_list(head)
    }

    fn on_response(
        &mut self,
        context: HookContext<'_>,
        _head: &RequestHead,
        response: &mut RestResponse,
    ) {
        let Some(Value::Array(page)) = response.body.as_mut() else {
            return;
        };
        let mut budget = MAX_FETCHES_PER_PAGE;

        let fetches: Vec<Fetch> = page
            .iter_mut()
            .flat_map(|message| self.look_at(message, &mut budget, context.now))
            .collect();

        background::queue(&mut self.effects, fetches);
    }

    fn on_background_fetched(
        &mut self,
        _context: HookContext<'_>,
        fetched: &[Fetched],
    ) -> Vec<Dispatch> {
        let settled: Vec<Snowflake> = fetched
            .iter()
            .filter_map(|item| self.resolve(item))
            .collect();

        let answered: Vec<Snowflake> = self
            .waiting
            .values()
            .filter(|(reference, _)| settled.contains(&reference.message))
            .filter_map(|(_, message)| Snowflake::field(message, "id"))
            .collect();

        answered
            .into_iter()
            .filter_map(|id| {
                let (reference, mut message) = self.waiting.get(&id)?.clone();
                let resolution = self.resolved.get(&reference.message)?;

                self.waiting.remove(&id);

                if *resolution == Resolution::Unavailable {
                    return None;
                }

                resolution.fill(&mut message);

                Some(Dispatch::new("MESSAGE_UPDATE", None, message))
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use vibecord_plugin_api::{FetchResponse, FetchTarget, Session};

    use super::*;
    use crate::testing::{NOW, context, head};

    fn reply(id: u64, referenced: u64) -> Value {
        json!({
            "id": id.to_string(),
            "type": 19,
            "channel_id": "40",
            "content": "answering",
            "message_reference": { "channel_id": "40", "message_id": referenced.to_string() },
        })
    }

    fn dispatch(plugin: &mut ValidReply, data: Value) -> Value {
        let session = Session::default();
        let mut event = Dispatch::new("MESSAGE_CREATE", Some(1), data);

        plugin.on_dispatch(context(&session), &mut event);

        event.data
    }

    fn fetches(plugin: &mut ValidReply) -> Vec<Fetch> {
        plugin
            .take_effects()
            .into_iter()
            .flat_map(|effect| match effect {
                Effect::Fetch(fetches) => fetches,
                Effect::Notify(_) | Effect::Save(_) | Effect::Gateway(_) | Effect::Timer { .. } => {
                    Vec::new()
                }
            })
            .collect()
    }

    fn answered(fetch: &Fetch, status: u16, body: Value) -> Fetched {
        Fetched {
            fetch: fetch.clone(),
            result: Ok(FetchResponse {
                status,
                content_type: Some("application/json".into()),
                body: body.to_string().into_bytes(),
            }),
        }
    }

    fn background(plugin: &mut ValidReply, fetched: &[Fetched]) -> Vec<Dispatch> {
        let session = Session::default();

        plugin.on_background_fetched(context(&session), fetched)
    }

    #[test]
    fn a_reply_without_its_message_gets_it_fetched_and_pushed() {
        let mut plugin = ValidReply::default();

        let shown = dispatch(&mut plugin, reply(50, 30));

        dispatch(&mut plugin, reply(51, 30));

        let requested = fetches(&mut plugin);

        assert_eq!(shown, reply(50, 30));
        assert_eq!(requested.len(), 1);
        assert_eq!(
            requested[0].target,
            FetchTarget::Discord {
                route: "/channels/40/messages?around=30&limit=1".into()
            }
        );

        let original = json!({ "id": "30", "channel_id": "40", "content": "the question" });
        let pushed = background(
            &mut plugin,
            &[answered(&requested[0], 200, json!([original]))],
        );

        assert_eq!(pushed.len(), 2);
        assert!(pushed.iter().all(|event| event.name == "MESSAGE_UPDATE"));
        assert_eq!(pushed[0].data["referenced_message"], original);
        assert_eq!(pushed[1].data["id"], json!("51"));

        let later = dispatch(&mut plugin, reply(52, 30));

        assert_eq!(later["referenced_message"], original);
        assert!(fetches(&mut plugin).is_empty());
    }

    #[test]
    fn deleted_and_unreachable_messages_and_loaded_replies() {
        let mut plugin = ValidReply::default();
        let session = Session::default();

        let mut loaded = reply(60, 31);
        let mut forward = reply(61, 32);

        loaded["referenced_message"] = Value::Null;
        forward["message_reference"]["type"] = json!(1);

        dispatch(&mut plugin, loaded);
        dispatch(&mut plugin, forward);

        assert!(fetches(&mut plugin).is_empty());

        let mut response = RestResponse {
            status: 200,
            body: Some(json!([reply(70, 33), reply(71, 34), reply(72, 35)])),
        };

        plugin.on_response(
            context(&session),
            &head(Method::GET, "/api/v9/channels/40/messages"),
            &mut response,
        );

        let requested = fetches(&mut plugin);

        assert_eq!(requested.len(), 3);

        let pushed = background(
            &mut plugin,
            &[
                answered(
                    &requested[0],
                    200,
                    json!([{ "id": "99", "content": "a neighbour" }]),
                ),
                answered(&requested[1], 403, json!({ "code": 50001 })),
                answered(&requested[2], 429, json!({})),
            ],
        );

        assert_eq!(pushed.len(), 1);
        assert_eq!(pushed[0].data["id"], json!("70"));
        assert_eq!(pushed[0].data["referenced_message"], Value::Null);

        dispatch(&mut plugin, reply(73, 34));
        dispatch(&mut plugin, reply(74, 35));

        let retried = fetches(&mut plugin);

        assert_eq!(retried.len(), 1);
        assert_eq!(retried[0].tag, "35");
    }

    #[test]
    fn a_request_left_unanswered_is_made_again_after_a_minute() {
        let mut plugin = ValidReply::default();
        let mut budget = 10;
        let later = Timestamp::from_unix_millis(NOW.unix_millis + 61_000);

        assert_eq!(
            plugin.look_at(&mut reply(50, 30), &mut budget, NOW).len(),
            1
        );
        assert!(
            plugin
                .look_at(&mut reply(51, 30), &mut budget, NOW)
                .is_empty()
        );
        assert_eq!(
            plugin.look_at(&mut reply(52, 30), &mut budget, later).len(),
            1
        );
    }
}
