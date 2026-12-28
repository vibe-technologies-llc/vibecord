use std::ops::Range;

use regex::Regex;
use serde_json::Value;
use vibecord_plugin_api::{
    Dispatch, DispatchFlow, HookContext, Plugin, PluginMeta, PluginSettings, RequestHead,
    RestResponse, SettingSpec,
};

use crate::{
    carriers,
    prose::{self, Segment},
    routes, terms,
};

const WORDS: &str = "words";
const BARS: &str = "||";
const ESCAPED_BARS: &str = r"\|\|";

static META: PluginMeta = PluginMeta {
    id: "content-warning",
    name: "Content Warning",
    description: "Hides words you choose behind spoilers in the messages you receive.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[],
    chat_commands: &[],
    settings: &[SettingSpec::text(
        WORDS,
        "Words to spoiler, separated by commas (letter case ignored).",
        "",
    )],
};

#[derive(Default)]
pub struct ContentWarning {
    pattern: Option<Regex>,
}

struct Layout {
    prose: Vec<Range<usize>>,
    spoilers: Vec<Range<usize>>,
    lone_bars: Option<usize>,
}

fn layout(content: &str) -> Layout {
    let mut prose = Vec::new();
    let mut code = Vec::new();
    let mut at = 0;

    for segment in prose::segments(content) {
        let (text, is_prose) = match segment {
            Segment::Prose(text) => (text, true),
            Segment::Verbatim(text) => (text, false),
        };
        let range = at..at + text.len();

        at = range.end;

        if is_prose {
            prose.push(range);
        } else if text.starts_with('`') {
            code.push(range);
        }
    }

    let bars: Vec<usize> = content
        .match_indices(BARS)
        .map(|(start, _)| start)
        .filter(|start| !content[..*start].ends_with('\\'))
        .filter(|start| !code.iter().any(|range| range.contains(start)))
        .collect();
    let (pairs, remainder) = bars.as_chunks::<2>();
    let lone_bars = remainder.first().copied();
    let spoilers = pairs
        .iter()
        .map(|[open, close]| *open..close + BARS.len())
        .collect();

    Layout {
        prose,
        spoilers,
        lone_bars,
    }
}

impl ContentWarning {
    fn spoiled(&self, content: &str) -> Option<String> {
        let pattern = self.pattern.as_ref()?;
        let layout = layout(content);

        let found: Vec<Range<usize>> = pattern
            .find_iter(content)
            .map(|found| found.range())
            .filter(|found| {
                layout
                    .prose
                    .iter()
                    .any(|range| range.start <= found.start && found.end <= range.end)
                    && !layout
                        .spoilers
                        .iter()
                        .any(|range| found.start < range.end && range.start < found.end)
            })
            .collect();

        if found.is_empty() {
            return None;
        }

        let mut output = content.to_owned();
        let mut edits: Vec<(Range<usize>, String)> = found
            .into_iter()
            .map(|range| {
                let wrapped = format!("{BARS}{}{BARS}", &content[range.clone()]);

                (range, wrapped)
            })
            .collect();

        if let Some(lone) = layout.lone_bars {
            edits.push((lone..lone + BARS.len(), ESCAPED_BARS.to_owned()));
        }

        edits.sort_by_key(|(range, _)| range.start);

        for (range, replacement) in edits.into_iter().rev() {
            output.replace_range(range, &replacement);
        }

        Some(output)
    }

    fn warn(&self, message: &mut Value) {
        carriers::each_body(message, &mut |body| {
            if let Some(Value::String(content)) = body.get_mut("content")
                && let Some(spoiled) = self.spoiled(content)
            {
                *content = spoiled;
            }
        });
    }
}

impl Plugin for ContentWarning {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn configure(&mut self, settings: &PluginSettings) {
        let words: Vec<&str> = terms::words(settings.text(WORDS))
            .into_iter()
            .filter(|word| !word.contains(['|', '`']))
            .collect();

        self.pattern = terms::whole_words(&words, true);
    }

    fn wants_dispatch(&self, name: &str) -> bool {
        self.pattern.is_some() && carriers::is_message_event(name)
    }

    fn on_dispatch(&mut self, _context: HookContext<'_>, event: &mut Dispatch) -> DispatchFlow {
        self.warn(&mut event.data);

        DispatchFlow::Forward
    }

    fn wants_response(&self, head: &RequestHead) -> bool {
        self.pattern.is_some() && routes::is_message_list(head)
    }

    fn on_response(
        &mut self,
        _context: HookContext<'_>,
        _head: &RequestHead,
        response: &mut RestResponse,
    ) {
        for message in carriers::page_messages(response) {
            self.warn(message);
        }
    }
}

#[cfg(test)]
mod tests {
    use http::Method;
    use serde_json::json;
    use vibecord_plugin_api::Session;

    use super::*;
    use crate::testing::{configured, context, head};

    fn plugin() -> ContentWarning {
        configured(ContentWarning::default(), json!({ "words": "spider, a|b" }))
    }

    #[test]
    fn whole_words_become_spoilers_once() {
        let plugin = plugin();
        let cases = [
            ("a Spider!", Some("a ||Spider||!")),
            ("spiders", None),
            ("||spider||", None),
            ("||a spider here||", None),
            ("`spider` and ```\nspider\n```", None),
            ("https://x.test/spider <@1> @spider :spider:", None),
            ("|| spider", Some(r"\|\| ||spider||")),
            (
                "spider || x || spider",
                Some("||spider|| || x || ||spider||"),
            ),
        ];

        for (input, expected) in cases {
            let once = plugin.spoiled(input);

            assert_eq!(once.as_deref(), expected, "{input}");

            if let Some(once) = once {
                assert_eq!(plugin.spoiled(&once), None, "{once}");
            }
        }
    }

    #[test]
    fn events_pages_and_quoted_messages_are_covered() {
        let mut plugin = plugin();
        let session = Session::default();
        let mut event = Dispatch::new(
            "MESSAGE_CREATE",
            Some(1),
            json!({ "content": "spider", "referenced_message": { "content": "spider" } }),
        );
        let mut response = RestResponse {
            status: 200,
            body: Some(json!([{ "content": "spider" }, { "content": 4 }])),
        };

        plugin.on_dispatch(context(&session), &mut event);
        plugin.on_response(
            context(&session),
            &head(Method::GET, "/api/v9/channels/1/messages"),
            &mut response,
        );

        assert_eq!(event.data["content"], "||spider||");
        assert_eq!(event.data["referenced_message"]["content"], "||spider||");
        assert_eq!(
            response.body,
            Some(json!([{ "content": "||spider||" }, { "content": 4 }]))
        );
        assert!(!ContentWarning::default().wants_dispatch("MESSAGE_CREATE"));
    }
}
