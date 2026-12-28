use regex::Regex;
use serde_json::Value;
use vibecord_plugin_api::{
    Dispatch, DispatchFlow, HookContext, Plugin, PluginMeta, PluginSettings, RequestHead,
    RestResponse, SettingSpec,
};

use crate::{carriers, routes, terms};

const KEYWORDS: &str = "keywords";
const REGEX: &str = "regex";
const IGNORE_CASE: &str = "ignore_case";
const SKIP_OWN: &str = "skip_own";

static META: PluginMeta = PluginMeta {
    id: "block-keywords",
    name: "Block Keywords",
    description: "Hides new messages containing your words. In loaded history they stay as empty messages, so Discord does not mistake a short page for the start of the channel.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[],
    chat_commands: &[],
    settings: &[
        SettingSpec::text(
            KEYWORDS,
            "Words to hide, separated by commas, or one pattern when regex is on.",
            "",
        ),
        SettingSpec::bool(
            REGEX,
            "Read the whole text as one regular expression.",
            false,
        ),
        SettingSpec::bool(IGNORE_CASE, "Match whatever the letter case.", true),
        SettingSpec::bool(SKIP_OWN, "Never hide your own messages.", true),
    ],
};

#[derive(Default)]
pub struct BlockKeywords {
    source: (String, bool, bool),
    pattern: Option<Regex>,
    skip_own: bool,
}

impl BlockKeywords {
    fn matches(&self, context: HookContext<'_>, message: &Value) -> bool {
        let Some(pattern) = &self.pattern else {
            return false;
        };

        if self.skip_own
            && carriers::author_of(message).is_some_and(|author| context.session.is_self(author))
        {
            return false;
        }

        let forwarded = message
            .get("message_snapshots")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|snapshot| snapshot.get("message"));

        std::iter::once(message)
            .chain(forwarded)
            .filter_map(|body| body.get("content").and_then(Value::as_str))
            .any(|content| !content.is_empty() && pattern.is_match(content))
    }

    fn blank_reference(&self, context: HookContext<'_>, message: &mut Value) {
        if let Some(referenced) = message.get_mut("referenced_message")
            && self.matches(context, referenced)
        {
            carriers::blank(referenced);
        }
    }
}

impl Plugin for BlockKeywords {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn configure(&mut self, settings: &PluginSettings) {
        let source = (
            settings.text(KEYWORDS).to_owned(),
            settings.bool(REGEX),
            settings.bool(IGNORE_CASE),
        );

        self.skip_own = settings.bool(SKIP_OWN);

        if source == self.source {
            return;
        }

        let (text, is_regex, ignore_case) = &source;

        self.pattern = if !is_regex {
            terms::whole_words(&terms::words(text), *ignore_case)
        } else if text.is_empty() {
            None
        } else {
            terms::pattern(text, *ignore_case)
                .inspect_err(|error| {
                    tracing::warn!(%error, "block keywords pattern is invalid and matches nothing");
                })
                .ok()
        };
        self.source = source;
    }

    fn wants_dispatch(&self, name: &str) -> bool {
        self.pattern.is_some() && carriers::is_message_event(name)
    }

    fn on_dispatch(&mut self, context: HookContext<'_>, event: &mut Dispatch) -> DispatchFlow {
        if self.matches(context, &event.data) {
            return DispatchFlow::Drop;
        }

        self.blank_reference(context, &mut event.data);

        DispatchFlow::Forward
    }

    fn wants_response(&self, head: &RequestHead) -> bool {
        self.pattern.is_some() && routes::is_message_list(head)
    }

    fn on_response(
        &mut self,
        context: HookContext<'_>,
        _head: &RequestHead,
        response: &mut RestResponse,
    ) {
        for message in carriers::page_messages(response) {
            if self.matches(context, message) {
                carriers::blank(message);
            }

            self.blank_reference(context, message);
        }
    }
}

#[cfg(test)]
mod tests {
    use http::Method;
    use serde_json::json;
    use vibecord_plugin_api::{Session, Snowflake};

    use super::*;
    use crate::testing::{configured, context, head};

    fn plugin(settings: Value) -> BlockKeywords {
        configured(BlockKeywords::default(), settings)
    }

    fn session() -> Session {
        Session {
            user_id: Some(Snowflake(1)),
            ..Session::default()
        }
    }

    fn message(author: &str, content: &str) -> Value {
        json!({
            "author": { "id": author },
            "content": content,
            "embeds": [{}],
            "attachments": [{}],
        })
    }

    fn flow(plugin: &mut BlockKeywords, data: Value) -> DispatchFlow {
        let mut event = Dispatch::new("MESSAGE_CREATE", Some(1), data);

        plugin.on_dispatch(context(&session()), &mut event)
    }

    #[test]
    fn listed_words_drop_whole_word_matches_only() {
        let mut plugin = plugin(json!({ "keywords": "spoiler, cat" }));

        assert_eq!(
            flow(&mut plugin, message("2", "A CAT!")),
            DispatchFlow::Drop
        );
        assert_eq!(
            flow(&mut plugin, message("2", "concatenate")),
            DispatchFlow::Forward
        );
        assert_eq!(
            flow(&mut plugin, message("1", "cat")),
            DispatchFlow::Forward
        );
        assert_eq!(
            flow(&mut plugin, json!({ "content": 5 })),
            DispatchFlow::Forward
        );
    }

    #[test]
    fn regex_case_and_own_messages_follow_the_settings() {
        let mut regex = plugin(json!({
            "keywords": "^a,b$",
            "regex": true,
            "ignore_case": false,
            "skip_own": false,
        }));
        let mut broken = plugin(json!({ "keywords": "(", "regex": true }));

        assert_eq!(flow(&mut regex, message("1", "a,b")), DispatchFlow::Drop);
        assert_eq!(flow(&mut regex, message("2", "A,B")), DispatchFlow::Forward);
        assert!(!broken.wants_dispatch("MESSAGE_CREATE"));
        assert_eq!(flow(&mut broken, message("2", "(")), DispatchFlow::Forward);
    }

    #[test]
    fn pages_keep_their_length_and_empty_matching_messages_and_references() {
        let mut plugin = plugin(json!({ "keywords": "cat" }));
        let page = head(Method::GET, "/api/v9/channels/5/messages");
        let mut reply = message("2", "look");

        reply["referenced_message"] = message("3", "cat");

        let mut response = RestResponse {
            status: 200,
            body: Some(json!([message("2", "cat"), reply, message("2", "dog")])),
        };

        plugin.on_response(context(&session()), &page, &mut response);

        let first = response.clone();

        plugin.on_response(context(&session()), &page, &mut response);

        let body = response.body.clone().unwrap();

        assert_eq!(response.body, first.body);
        assert_eq!(body.as_array().unwrap().len(), 3);
        assert_eq!(body[0]["content"], "");
        assert_eq!(body[0]["embeds"], json!([]));
        assert_eq!(body[0]["attachments"], json!([]));
        assert_eq!(body[1]["content"], "look");
        assert_eq!(body[1]["referenced_message"]["content"], "");
        assert_eq!(body[2], message("2", "dog"));
    }
}
