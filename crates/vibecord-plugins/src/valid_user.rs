use std::collections::{HashMap, hash_map::Entry};

use http::Method;
use serde_json::Value;
use vibecord_plugin_api::{
    Dispatch, DispatchFlow, Effect, Fetch, Fetched, HookContext, Plugin, PluginMeta, RequestHead,
    RestResponse, Snowflake, Timestamp,
};

use crate::{background, bounded::Bounded, routes};

const REMEMBERED_USERS: usize = 5000;
const REMEMBERED_MESSAGES: usize = 500;
const MAX_FETCHES_PER_MESSAGE: usize = 5;
const MAX_FETCHES_PER_PAGE: usize = 10;
const MENTION_OPEN: &str = "<@";

static META: PluginMeta = PluginMeta {
    id: "valid-user",
    name: "Valid User",
    description: "Loads the people a message mentions (in its text or a bot's embed) whom the client has never seen, so they show by name instead of as unknown-user.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[],
    chat_commands: &[],
    settings: &[],
};

fn mentioned_in(text: &str, ids: &mut Vec<Snowflake>) {
    for (start, _) in text.match_indices(MENTION_OPEN) {
        let rest = &text[start + MENTION_OPEN.len()..];
        let rest = rest.strip_prefix('!').unwrap_or(rest);
        let digits = rest.bytes().take_while(u8::is_ascii_digit).count();

        if rest[digits..].starts_with('>')
            && let Ok(id) = rest[..digits].parse()
            && !ids.contains(&id)
        {
            ids.push(id);
        }
    }
}

fn embed_texts(embed: &Value) -> impl Iterator<Item = &str> {
    let direct = [
        embed.get("title"),
        embed.get("description"),
        embed.get("author").and_then(|author| author.get("name")),
        embed.get("footer").and_then(|footer| footer.get("text")),
    ];
    let fields = embed
        .get("fields")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .flat_map(|field| [field.get("name"), field.get("value")]);

    direct
        .into_iter()
        .chain(fields)
        .flatten()
        .filter_map(Value::as_str)
}

fn mentioned(message: &Value) -> Vec<Snowflake> {
    let mut ids = Vec::new();

    if let Some(content) = message.get("content").and_then(Value::as_str) {
        mentioned_in(content, &mut ids);
    }

    for embed in message
        .get("embeds")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        for text in embed_texts(embed) {
            mentioned_in(text, &mut ids);
        }
    }

    ids
}

fn carried(message: &Value) -> Vec<Snowflake> {
    let author = |message: &Value| {
        message
            .get("author")
            .and_then(|author| Snowflake::field(author, "id"))
    };
    let mentions = message
        .get("mentions")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|user| Snowflake::field(user, "id"));
    let replied = message.get("referenced_message").and_then(author);

    author(message)
        .into_iter()
        .chain(mentions)
        .chain(replied)
        .collect()
}

fn add_mentions(message: &mut Value, users: &[Value]) {
    if users.is_empty() {
        return;
    }

    let Some(message) = message.as_object_mut() else {
        return;
    };
    let mentions = message
        .entry("mentions")
        .or_insert_with(|| Value::Array(Vec::new()));

    if let Some(mentions) = mentions.as_array_mut() {
        mentions.extend(users.iter().cloned());
    }
}

pub struct ValidUser {
    seen: Bounded<Snowflake, ()>,
    fetched: Bounded<Snowflake, Option<Value>>,
    waiting: Bounded<Snowflake, Value>,
    requested: HashMap<Snowflake, Timestamp>,
    effects: Vec<Effect>,
}

impl Default for ValidUser {
    fn default() -> Self {
        Self {
            seen: Bounded::new(REMEMBERED_USERS),
            fetched: Bounded::new(REMEMBERED_USERS),
            waiting: Bounded::new(REMEMBERED_MESSAGES),
            requested: HashMap::new(),
            effects: Vec::new(),
        }
    }
}

impl ValidUser {
    fn missing(&self, message: &Value, own: Option<Snowflake>) -> Vec<Snowflake> {
        let carried = carried(message);

        mentioned(message)
            .into_iter()
            .filter(|id| Some(*id) != own && !carried.contains(id) && !self.seen.contains(id))
            .collect()
    }

    fn known_users(&self, ids: &[Snowflake]) -> Vec<Value> {
        ids.iter()
            .filter_map(|id| self.fetched.get(id).cloned().flatten())
            .collect()
    }

    fn look_at(
        &mut self,
        message: &mut Value,
        own: Option<Snowflake>,
        budget: &mut usize,
        now: Timestamp,
    ) -> Vec<Fetch> {
        if message.get("author").is_none() {
            return Vec::new();
        }

        let missing = self.missing(message, own);

        for id in carried(message) {
            self.seen.insert(id, ());
        }

        let unresolved: Vec<Snowflake> = missing
            .iter()
            .copied()
            .filter(|id| !self.fetched.contains(id))
            .collect();

        add_mentions(message, &self.known_users(&missing));

        if unresolved.is_empty() {
            return Vec::new();
        }

        if let Some(id) = Snowflake::field(message, "id") {
            self.waiting.insert(id, message.clone());
        }

        self.requested
            .retain(|_, since| background::in_flight(*since, now));

        let mut fetches = Vec::new();

        for id in unresolved.into_iter().take(MAX_FETCHES_PER_MESSAGE) {
            if *budget == 0 {
                break;
            }

            if let Entry::Vacant(slot) = self.requested.entry(id) {
                *budget -= 1;
                slot.insert(now);
                fetches.push(
                    Fetch::discord(Method::GET, format!("/users/{id}")).tagged(id.to_string()),
                );
            }
        }

        fetches
    }

    fn resolve(&mut self, fetched: &Fetched) -> Option<Snowflake> {
        let id: Snowflake = fetched.fetch.tag.parse().ok()?;

        self.requested.remove(&id);

        if background::retry_later(fetched) {
            return None;
        }

        let user = fetched
            .response()
            .filter(|response| response.is_success())
            .and_then(|response| response.json())
            .filter(|user| Snowflake::field(user, "id") == Some(id));

        self.fetched.insert(id, user);

        Some(id)
    }
}

impl Plugin for ValidUser {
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
        let mut budget = MAX_FETCHES_PER_MESSAGE;

        let fetches = self.look_at(
            &mut event.data,
            context.session.user_id,
            &mut budget,
            context.now,
        );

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
            .flat_map(|message| {
                self.look_at(message, context.session.user_id, &mut budget, context.now)
            })
            .collect();

        background::queue(&mut self.effects, fetches);
    }

    fn on_background_fetched(
        &mut self,
        context: HookContext<'_>,
        fetched: &[Fetched],
    ) -> Vec<Dispatch> {
        let settled: Vec<Snowflake> = fetched
            .iter()
            .filter_map(|item| self.resolve(item))
            .collect();
        let own = context.session.user_id;

        let touched: Vec<Snowflake> = self
            .waiting
            .values()
            .filter(|message| {
                self.missing(message, own)
                    .iter()
                    .any(|id| settled.contains(id))
            })
            .filter_map(|message| Snowflake::field(message, "id"))
            .collect();

        touched
            .into_iter()
            .filter_map(|id| {
                let mut message = self.waiting.get(&id)?.clone();

                let missing = self.missing(&message, own);
                let users = self.known_users(&missing);

                if missing.iter().all(|id| self.fetched.contains(id)) {
                    self.waiting.remove(&id);
                }

                if users.is_empty() {
                    return None;
                }

                add_mentions(&mut message, &users);

                if let Some(waiting) = self.waiting.get_mut(&id) {
                    *waiting = message.clone();
                }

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
    use crate::testing::{context, head};

    fn message(id: u64, content: &str, embeds: Value) -> Value {
        json!({
            "id": id.to_string(),
            "channel_id": "40",
            "author": { "id": "1", "username": "bot" },
            "content": content,
            "mentions": [{ "id": "2", "username": "named" }],
            "embeds": embeds,
        })
    }

    fn session() -> Session {
        Session {
            user_id: Some(Snowflake(9)),
            ..Session::default()
        }
    }

    fn dispatch(plugin: &mut ValidUser, data: Value) -> Value {
        let session = session();
        let mut event = Dispatch::new("MESSAGE_CREATE", Some(1), data);

        plugin.on_dispatch(context(&session), &mut event);

        event.data
    }

    fn fetches(plugin: &mut ValidUser) -> Vec<Fetch> {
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

    fn background(plugin: &mut ValidUser, fetched: &[Fetched]) -> Vec<Dispatch> {
        let session = session();

        plugin.on_background_fetched(context(&session), fetched)
    }

    #[test]
    fn mentions_are_read_from_text_and_embeds() {
        let embeds = json!([{
            "title": "<@5>",
            "description": "top: <@!6> and <@6>, not <@7 or <@&8> or <#9>",
            "fields": [{ "name": "x", "value": "<@10>" }],
            "footer": { "text": "<@11>" },
        }]);

        assert_eq!(
            mentioned(&message(1, "hi <@3> <@!4>", embeds)),
            [3, 4, 5, 6, 11, 10].map(Snowflake).to_vec()
        );
    }

    #[test]
    fn unseen_mentions_are_fetched_and_pushed_as_mentions() {
        let mut plugin = ValidUser::default();
        let embeds =
            json!([{ "description": "1st <@5>, 2nd <@6>, you <@9>, author <@1>, named <@2>" }]);

        dispatch(
            &mut plugin,
            json!({ "id": "20", "author": { "id": "6" }, "content": "" }),
        );

        let shown = dispatch(&mut plugin, message(50, "", embeds.clone()));
        let requested = fetches(&mut plugin);

        assert_eq!(shown, message(50, "", embeds.clone()));
        assert_eq!(requested.len(), 1);
        assert_eq!(
            requested[0].target,
            FetchTarget::Discord {
                route: "/users/5".into()
            }
        );

        let user = json!({ "id": "5", "username": "ranked", "global_name": "Ranked" });
        let pushed = background(&mut plugin, &[answered(&requested[0], 200, user.clone())]);

        assert_eq!(pushed.len(), 1);
        assert_eq!(pushed[0].name, "MESSAGE_UPDATE");
        assert_eq!(
            pushed[0].data["mentions"],
            json!([{ "id": "2", "username": "named" }, user])
        );

        let later = dispatch(&mut plugin, message(51, "<@5>", json!([])));

        assert_eq!(later["mentions"][1]["username"], json!("ranked"));
        assert!(fetches(&mut plugin).is_empty());

        let partial =
            json!({ "id": "52", "channel_id": "40", "embeds": [{ "description": "<@5>" }] });

        assert_eq!(dispatch(&mut plugin, partial.clone()), partial);
    }

    #[test]
    fn missing_users_are_remembered_and_rate_limits_retried() {
        let mut plugin = ValidUser::default();
        let session = session();
        let mut response = RestResponse {
            status: 200,
            body: Some(json!([
                message(60, "<@5> <@6>", json!([])),
                message(61, "<@5>", json!([])),
            ])),
        };

        plugin.on_response(
            context(&session),
            &head(Method::GET, "/api/v9/channels/40/messages"),
            &mut response,
        );

        let requested = fetches(&mut plugin);

        assert_eq!(requested.len(), 2);

        let pushed = background(
            &mut plugin,
            &[
                answered(&requested[0], 404, json!({ "code": 10013 })),
                answered(&requested[1], 429, json!({})),
            ],
        );

        assert!(pushed.is_empty());

        dispatch(&mut plugin, message(62, "<@5> <@6>", json!([])));

        let retried = fetches(&mut plugin);

        assert_eq!(retried.len(), 1);
        assert_eq!(retried[0].tag, "6");
    }
}
