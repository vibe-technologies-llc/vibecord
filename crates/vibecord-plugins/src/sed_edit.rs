use http::Method;
use regex::RegexBuilder;
use serde_json::{Value, json};
use vibecord_plugin_api::{
    Dispatch, DispatchFlow, Fetch, Fetched, HookContext, Plugin, PluginMeta, RequestFlow,
    RequestHead, RestRequest, Snowflake, SyntheticResponse,
};

use crate::{bounded::Bounded, routes, typed_send};

const PREFIX: &str = "s/";
const EDIT_TAG: &str = "edit";
const DEFAULT_MESSAGE: u64 = 0;
const REPLY_MESSAGE: u64 = 19;
const MAX_CHANNELS: usize = 500;
const MESSAGE_LIMIT: usize = 2000;
const REGEX_SIZE_LIMIT: usize = 1 << 20;

static META: PluginMeta = PluginMeta {
    id: "sed-edit",
    name: "Sed Edit",
    description: "Send s/find/replace/ to correct your last message in the channel instead of posting it; the flags i and g ignore case and replace every match.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[],
    chat_commands: &[],
    settings: &[],
};

struct Own {
    id: Snowflake,
    content: String,
}

pub struct SedEdit {
    last: Bounded<Snowflake, Own>,
}

impl Default for SedEdit {
    fn default() -> Self {
        Self {
            last: Bounded::new(MAX_CHANNELS),
        }
    }
}

struct Substitution {
    find: String,
    replace: String,
    ignore_case: bool,
    every_match: bool,
}

fn parts(expression: &str) -> Vec<String> {
    let mut parts = vec![String::new()];
    let mut letters = expression.chars();

    while let Some(letter) = letters.next() {
        let Some(part) = parts.last_mut() else {
            break;
        };

        match letter {
            '/' => parts.push(String::new()),

            '\\' => match letters.next() {
                Some('/') => part.push('/'),
                Some(escaped) => part.extend(['\\', escaped]),
                None => part.push('\\'),
            },

            _ => part.push(letter),
        }
    }

    parts
}

fn substitution(content: &str) -> Option<Substitution> {
    let [find, replace, flags] =
        <[String; 3]>::try_from(parts(content.strip_prefix(PREFIX)?)).ok()?;

    if find.is_empty() || !flags.chars().all(|flag| matches!(flag, 'i' | 'g')) {
        return None;
    }

    Some(Substitution {
        find,
        replace,
        ignore_case: flags.contains('i'),
        every_match: flags.contains('g'),
    })
}

impl Substitution {
    fn applied(&self, text: &str) -> Option<String> {
        let regex = RegexBuilder::new(&self.find)
            .case_insensitive(self.ignore_case)
            .size_limit(REGEX_SIZE_LIMIT)
            .build()
            .ok()?;
        let replacement = self.replace.replace("$&", "${0}");

        let result = if self.every_match {
            regex.replace_all(text, replacement.as_str())
        } else {
            regex.replace(text, replacement.as_str())
        };

        (result != text && !result.trim().is_empty() && result.chars().count() <= MESSAGE_LIMIT)
            .then(|| result.into_owned())
    }
}

impl SedEdit {
    fn forget(&mut self, channel: Snowflake, message: Option<Snowflake>) {
        if self
            .last
            .get(&channel)
            .is_some_and(|own| Some(own.id) == message)
        {
            self.last.remove(&channel);
        }
    }

    fn remember(&mut self, context: HookContext<'_>, message: &Value) {
        let author = message
            .get("author")
            .and_then(|author| Snowflake::field(author, "id"));
        let kind = message
            .get("type")
            .and_then(Value::as_u64)
            .unwrap_or(DEFAULT_MESSAGE);

        if !author.is_some_and(|author| context.session.is_self(author))
            || !matches!(kind, DEFAULT_MESSAGE | REPLY_MESSAGE)
            || typed_send::is_ephemeral(message)
        {
            return;
        }

        if let Some(channel) = Snowflake::field(message, "channel_id")
            && let Some(id) = Snowflake::field(message, "id")
            && let Some(content) = message.get("content").and_then(Value::as_str)
        {
            self.last.insert(
                channel,
                Own {
                    id,
                    content: content.to_owned(),
                },
            );
        }
    }

    fn edit_for(&self, request: &RestRequest) -> Option<Fetch> {
        let channel = routes::channel_of(&request.head)?;
        let substitution = substitution(typed_send::text_only(request)?)?;
        let own = self.last.get(&channel)?;

        let content = substitution.applied(&own.content)?;

        Some(
            Fetch::discord(
                Method::PATCH,
                format!("/channels/{channel}/messages/{}", own.id),
            )
            .json(json!({ "content": content }))
            .tagged(EDIT_TAG),
        )
    }
}

impl Plugin for SedEdit {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn wants_dispatch(&self, name: &str) -> bool {
        matches!(
            name,
            "READY"
                | "MESSAGE_CREATE"
                | "MESSAGE_UPDATE"
                | "MESSAGE_DELETE"
                | "MESSAGE_DELETE_BULK"
        )
    }

    fn on_dispatch(&mut self, context: HookContext<'_>, event: &mut Dispatch) -> DispatchFlow {
        let data = &event.data;
        let channel = Snowflake::field(data, "channel_id");

        match event.name.as_str() {
            "READY" => self.last.clear(),
            "MESSAGE_CREATE" => self.remember(context, data),

            "MESSAGE_UPDATE" => {
                if let Some(own) = channel.and_then(|channel| self.last.get_mut(&channel))
                    && Snowflake::field(data, "id") == Some(own.id)
                    && let Some(content) = data.get("content").and_then(Value::as_str)
                {
                    own.content = content.to_owned();
                }
            }

            "MESSAGE_DELETE" => {
                if let Some(channel) = channel {
                    self.forget(channel, Snowflake::field(data, "id"));
                }
            }

            _ => {
                if let Some(channel) = channel {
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
        }

        DispatchFlow::Forward
    }

    fn wants_request(&self, head: &RequestHead) -> bool {
        !self.last.is_empty() && routes::is_message_send(head)
    }

    fn on_request(&mut self, _context: HookContext<'_>, request: &mut RestRequest) -> RequestFlow {
        match self.edit_for(request) {
            Some(edit) => RequestFlow::Fetch(vec![edit]),
            None => RequestFlow::Forward,
        }
    }

    fn on_request_fetched(
        &mut self,
        _context: HookContext<'_>,
        _request: &mut RestRequest,
        fetched: &[Fetched],
    ) -> RequestFlow {
        if typed_send::succeeded(fetched, EDIT_TAG) {
            RequestFlow::Respond(SyntheticResponse::no_content())
        } else {
            RequestFlow::Forward
        }
    }
}

#[cfg(test)]
mod tests {
    use vibecord_plugin_api::{FetchTarget, Session};

    use super::*;
    use crate::testing::{context, head, request};

    fn session() -> Session {
        Session {
            user_id: Some(Snowflake(1)),
            ..Session::default()
        }
    }

    fn event(plugin: &mut SedEdit, name: &str, data: Value) {
        assert!(plugin.wants_dispatch(name));

        plugin.on_dispatch(context(&session()), &mut Dispatch::new(name, None, data));
    }

    fn created(plugin: &mut SedEdit, id: &str, author: &str, content: &str) {
        event(
            plugin,
            "MESSAGE_CREATE",
            json!({ "id": id, "channel_id": "5", "author": { "id": author }, "content": content }),
        );
    }

    fn send(plugin: &mut SedEdit, body: Value) -> RequestFlow {
        let mut send = request(Method::POST, "/api/v9/channels/5/messages", body);

        plugin.on_request(context(&session()), &mut send)
    }

    fn edit(plugin: &mut SedEdit, content: &str) -> Option<(String, Value)> {
        match send(plugin, json!({ "content": content })) {
            RequestFlow::Fetch(fetches) => {
                let FetchTarget::Discord { route } = &fetches[0].target else {
                    panic!("not a Discord fetch");
                };

                assert_eq!(fetches[0].method, Method::PATCH);

                Some((route.clone(), fetches[0].body.clone()?["content"].clone()))
            }

            _ => None,
        }
    }

    fn patched(content: &str) -> Option<(String, Value)> {
        Some(("/channels/5/messages/10".to_owned(), json!(content)))
    }

    #[test]
    fn a_substitution_edits_the_last_own_message() {
        let mut plugin = SedEdit::default();

        created(&mut plugin, "10", "1", "teh cat teh hat");
        created(&mut plugin, "11", "2", "teh other");

        assert_eq!(edit(&mut plugin, "s/teh/the/"), patched("the cat teh hat"));
        assert_eq!(edit(&mut plugin, "s/TEH/a/gi"), patched("a cat a hat"));
        assert_eq!(
            edit(&mut plugin, r"s/(c)at/\/$1$&/"),
            patched("teh /ccat teh hat")
        );
    }

    #[test]
    fn anything_else_is_sent_as_typed() {
        let mut plugin = SedEdit::default();

        assert!(!plugin.wants_request(&head(Method::POST, "/api/v9/channels/5/messages")));

        created(&mut plugin, "10", "1", "teh cat");

        for content in [
            "s/teh/the",
            "s/teh/the/x",
            "s//the/",
            "s/(/the/",
            "s/dog/the/",
            "s/.*//",
            "say s/teh/the/",
            "s/a/b/c/",
        ] {
            assert_eq!(
                send(&mut plugin, json!({ "content": content })),
                RequestFlow::Forward
            );
        }

        assert_eq!(
            send(
                &mut plugin,
                json!({ "content": "s/teh/the/", "attachments": [{ "id": "0" }] })
            ),
            RequestFlow::Forward
        );
    }

    #[test]
    fn edits_and_deletions_are_followed() {
        let mut plugin = SedEdit::default();

        created(&mut plugin, "10", "1", "teh");
        event(
            &mut plugin,
            "MESSAGE_UPDATE",
            json!({ "id": "10", "channel_id": "5", "content": "teh end" }),
        );

        assert_eq!(edit(&mut plugin, "s/teh/the/"), patched("the end"));

        event(
            &mut plugin,
            "MESSAGE_DELETE",
            json!({ "id": "10", "channel_id": "5" }),
        );

        assert_eq!(edit(&mut plugin, "s/teh/the/"), None);

        created(&mut plugin, "10", "1", "teh");
        event(
            &mut plugin,
            "MESSAGE_DELETE_BULK",
            json!({ "ids": ["10"], "channel_id": "5" }),
        );

        assert_eq!(edit(&mut plugin, "s/teh/the/"), None);
    }

    #[test]
    fn the_send_is_swallowed_only_when_the_edit_lands() {
        let mut plugin = SedEdit::default();
        let mut send = request(
            Method::POST,
            "/api/v9/channels/5/messages",
            json!({ "content": "s/teh/the/" }),
        );

        created(&mut plugin, "10", "1", "teh");

        let RequestFlow::Fetch(fetches) = plugin.on_request(context(&session()), &mut send) else {
            panic!("expected an edit");
        };

        for (status, expected) in [
            (200, RequestFlow::Respond(SyntheticResponse::no_content())),
            (403, RequestFlow::Forward),
        ] {
            let fetched = crate::testing::fetched(fetches[0].clone(), status);

            assert_eq!(
                plugin.on_request_fetched(context(&session()), &mut send, &[fetched]),
                expected
            );
        }
    }
}
