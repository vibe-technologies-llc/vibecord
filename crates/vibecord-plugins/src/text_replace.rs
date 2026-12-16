use regex::{Regex, RegexBuilder};
use serde_json::{Value, json};
use vibecord_plugin_api::{
    ChatCommand, ChatInvocation, ChatOption, ChatOptionKind, CommandReply, Effect, HookContext,
    Plugin, PluginMeta, RequestFlow, RequestHead, RestRequest,
};

use crate::{markdown, routes};

const ADD: &str = "text-replace-add";
const LIST: &str = "text-replace-list";
const REMOVE: &str = "text-replace-remove";
const FIND: &str = "find";
const REPLACE: &str = "replace";
const IS_REGEX: &str = "regex";
const ONLY_IF_INCLUDES: &str = "only_if_includes";
const NUMBER: &str = "number";
const RULES_VERSION: u64 = 1;
const MAX_RULES: usize = 100;
const REGEX_SIZE_LIMIT: usize = 1 << 20;
const JS_FLAGS: &str = "gimsuy";

static META: PluginMeta = PluginMeta {
    id: "text-replace",
    name: "Text Replace",
    description: "Replaces text in the messages you send by rules you add with /text-replace-add, plain or as regular expressions.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[],
    chat_commands: &[
        ChatCommand {
            name: ADD,
            description: "Add a rule that replaces text in your messages",
            options: &[
                ChatOption {
                    name: FIND,
                    description: "Text to find, or a regular expression such as /colou?r/gi",
                    kind: ChatOptionKind::Text,
                    required: true,
                },
                ChatOption {
                    name: REPLACE,
                    description: "What to put instead ($1 names a regex group); empty removes it",
                    kind: ChatOptionKind::Text,
                    required: false,
                },
                ChatOption {
                    name: IS_REGEX,
                    description: "Read find as a regular expression",
                    kind: ChatOptionKind::Bool,
                    required: false,
                },
                ChatOption {
                    name: ONLY_IF_INCLUDES,
                    description: "Apply only to messages containing this text",
                    kind: ChatOptionKind::Text,
                    required: false,
                },
            ],
        },
        ChatCommand {
            name: LIST,
            description: "List your text replacement rules",
            options: &[],
        },
        ChatCommand {
            name: REMOVE,
            description: "Remove a text replacement rule by its number",
            options: &[ChatOption {
                name: NUMBER,
                description: "The rule's number in /text-replace-list",
                kind: ChatOptionKind::Integer,
                required: true,
            }],
        },
    ],
    settings: &[],
};

#[derive(Clone, Debug, PartialEq, Eq)]
struct Rule {
    find: String,
    replace: String,
    is_regex: bool,
    only_if_includes: String,
}

#[derive(Debug)]
enum Matcher {
    Plain,
    Pattern { regex: Regex, every_match: bool },
}

#[derive(Debug)]
struct Compiled {
    rule: Rule,
    matcher: Matcher,
}

fn compile(rule: Rule) -> Result<Compiled, regex::Error> {
    if !rule.is_regex {
        return Ok(Compiled {
            rule,
            matcher: Matcher::Plain,
        });
    }

    let slashed = rule
        .find
        .strip_prefix('/')
        .and_then(|rest| rest.rsplit_once('/'))
        .filter(|(_, flags)| flags.chars().all(|flag| JS_FLAGS.contains(flag)));

    let (pattern, every_match) = match slashed {
        Some((pattern, flags)) => {
            let inline: String = flags
                .chars()
                .filter(|flag| matches!(flag, 'i' | 'm' | 's'))
                .collect();
            let pattern = if inline.is_empty() {
                pattern.to_owned()
            } else {
                format!("(?{inline}){pattern}")
            };

            (pattern, flags.contains('g'))
        }

        None => (rule.find.clone(), true),
    };

    let regex = RegexBuilder::new(&pattern)
        .size_limit(REGEX_SIZE_LIMIT)
        .build()?;

    Ok(Compiled {
        rule,
        matcher: Matcher::Pattern { regex, every_match },
    })
}

impl Compiled {
    fn apply(&self, text: &str) -> String {
        if !self.rule.only_if_includes.is_empty() && !text.contains(&self.rule.only_if_includes) {
            return text.to_owned();
        }

        match &self.matcher {
            Matcher::Plain if self.rule.find.is_empty() => text.to_owned(),
            Matcher::Plain => text.replace(&self.rule.find, &self.rule.replace),

            Matcher::Pattern { regex, every_match } => {
                let replacement = self.rule.replace.replace("$&", "${0}");

                if *every_match {
                    regex.replace_all(text, replacement.as_str()).into_owned()
                } else {
                    regex.replace(text, replacement.as_str()).into_owned()
                }
            }
        }
    }
}

#[derive(Default)]
pub struct TextReplace {
    rules: Vec<Compiled>,
    pending: Vec<Effect>,
}

impl TextReplace {
    fn save(&mut self) {
        self.pending.push(Effect::Save(json!({
            "version": RULES_VERSION,
            "rules": self.rules.iter().map(|compiled| json!({
                "find": compiled.rule.find,
                "replace": compiled.rule.replace,
                "regex": compiled.rule.is_regex,
                "only_if_includes": compiled.rule.only_if_includes,
            })).collect::<Vec<_>>(),
        })));
    }

    fn describe(index: usize, rule: &Rule) -> String {
        let kind = if rule.is_regex { "regex " } else { "" };
        let mut line = format!(
            "{}. {kind}`{}` → `{}`",
            index + 1,
            markdown::escape_fences(&rule.find),
            markdown::escape_fences(&rule.replace)
        );

        if !rule.only_if_includes.is_empty() {
            line.push_str(&format!(
                " when the message has `{}`",
                markdown::escape_fences(&rule.only_if_includes)
            ));
        }

        line
    }

    fn add(&mut self, invocation: &ChatInvocation<'_>) -> String {
        if self.rules.len() >= MAX_RULES {
            return format!("Text Replace keeps at most {MAX_RULES} rules; remove one first.");
        }

        let rule = Rule {
            find: invocation.text(FIND).unwrap_or_default().to_owned(),
            replace: invocation.text(REPLACE).unwrap_or_default().to_owned(),
            is_regex: invocation.bool(IS_REGEX).unwrap_or(false),
            only_if_includes: invocation
                .text(ONLY_IF_INCLUDES)
                .unwrap_or_default()
                .to_owned(),
        };

        if rule.find.is_empty() {
            return "A rule needs text to find.".to_owned();
        }

        match compile(rule) {
            Ok(compiled) => {
                let line = Self::describe(self.rules.len(), &compiled.rule);

                self.rules.push(compiled);
                self.save();

                format!("Added rule {line}")
            }

            Err(error) => format!("That is not a regular expression vibecord can use: {error}"),
        }
    }

    fn remove(&mut self, invocation: &ChatInvocation<'_>) -> String {
        let index = invocation
            .integer(NUMBER)
            .and_then(|number| usize::try_from(number).ok())
            .and_then(|number| number.checked_sub(1))
            .filter(|index| *index < self.rules.len());

        let Some(index) = index else {
            return "There is no rule with that number; see /text-replace-list.".to_owned();
        };

        let removed = self.rules.remove(index);

        self.save();

        format!("Removed {}", Self::describe(index, &removed.rule))
    }

    fn list(&self) -> String {
        if self.rules.is_empty() {
            return "You have no text replacement rules; add one with /text-replace-add."
                .to_owned();
        }

        self.rules
            .iter()
            .enumerate()
            .map(|(index, compiled)| Self::describe(index, &compiled.rule))
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn replaced(&self, text: &str) -> Option<String> {
        let result = self
            .rules
            .iter()
            .fold(text.to_owned(), |current, rule| rule.apply(&current));

        (result != text).then_some(result)
    }
}

impl Plugin for TextReplace {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn syncs_saved_state(&self) -> bool {
        true
    }

    fn restore(&mut self, saved: &Value) {
        if saved.get("version").and_then(Value::as_u64) != Some(RULES_VERSION) {
            return;
        }

        self.rules = saved
            .get("rules")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|rule| {
                let text = |key: &str| rule.get(key).and_then(Value::as_str).map(str::to_owned);

                compile(Rule {
                    find: text("find")?,
                    replace: text("replace").unwrap_or_default(),
                    is_regex: rule.get("regex").and_then(Value::as_bool).unwrap_or(false),
                    only_if_includes: text("only_if_includes").unwrap_or_default(),
                })
                .ok()
            })
            .take(MAX_RULES)
            .collect();
    }

    fn take_effects(&mut self) -> Vec<Effect> {
        std::mem::take(&mut self.pending)
    }

    fn wants_request(&self, head: &RequestHead) -> bool {
        !self.rules.is_empty() && (routes::is_message_send(head) || routes::is_message_edit(head))
    }

    fn on_request(&mut self, _context: HookContext<'_>, request: &mut RestRequest) -> RequestFlow {
        let content = request
            .body
            .as_mut()
            .and_then(|body| body.get_mut("content"));

        if let Some(Value::String(text)) = content
            && let Some(replaced) = self.replaced(text)
        {
            *text = replaced;
        }

        RequestFlow::Forward
    }

    fn on_chat_command(
        &mut self,
        _context: HookContext<'_>,
        invocation: &ChatInvocation<'_>,
    ) -> CommandReply {
        CommandReply::text(match invocation.command {
            ADD => self.add(invocation),
            REMOVE => self.remove(invocation),
            _ => self.list(),
        })
    }
}

#[cfg(test)]
mod tests {
    use http::Method;
    use vibecord_plugin_api::{Session, Snowflake};

    use super::*;
    use crate::testing::{context, request};

    fn run(plugin: &mut TextReplace, command: &str, options: Vec<(&str, Value)>) -> String {
        let session = Session::default();
        let options: Vec<(String, Value)> = options
            .into_iter()
            .map(|(name, value)| (name.to_owned(), value))
            .collect();

        plugin
            .on_chat_command(
                context(&session),
                &ChatInvocation {
                    command,
                    channel_id: Snowflake(1),
                    guild_id: None,
                    options: &options,
                },
            )
            .content
    }

    fn add(plugin: &mut TextReplace, find: &str, replace: &str, is_regex: bool) -> String {
        run(
            plugin,
            ADD,
            vec![
                (FIND, json!(find)),
                (REPLACE, json!(replace)),
                (IS_REGEX, json!(is_regex)),
            ],
        )
    }

    fn sent(plugin: &mut TextReplace, content: &str) -> Value {
        let session = Session::default();
        let mut send = request(
            Method::POST,
            "/api/v9/channels/1/messages",
            json!({ "content": content }),
        );

        assert!(plugin.wants_request(&send.head));

        plugin.on_request(context(&session), &mut send);

        send.body.unwrap()["content"].clone()
    }

    #[test]
    fn plain_and_regex_rules_apply_in_order() {
        let mut plugin = TextReplace::default();

        add(&mut plugin, "teh", "the", false);
        add(&mut plugin, "/colou?r/gi", "hue", true);
        add(&mut plugin, r"(\w+)@(\w+)", "$2 at $1", true);

        assert_eq!(
            sent(&mut plugin, "teh Colour and teh color of me@home"),
            json!("the hue and the hue of home at me")
        );
    }

    #[test]
    fn a_slashed_regex_without_g_replaces_once() {
        let mut plugin = TextReplace::default();

        add(&mut plugin, "/a/", "b", true);

        assert_eq!(sent(&mut plugin, "aaa"), json!("baa"));
    }

    #[test]
    fn rules_can_wait_for_a_word() {
        let mut plugin = TextReplace::default();

        run(
            &mut plugin,
            ADD,
            vec![
                (FIND, json!("!")),
                (REPLACE, json!("!!")),
                (ONLY_IF_INCLUDES, json!("wow")),
            ],
        );

        assert_eq!(sent(&mut plugin, "hi!"), json!("hi!"));
        assert_eq!(sent(&mut plugin, "wow!"), json!("wow!!"));
    }

    #[test]
    fn rules_are_listed_removed_and_saved() {
        let mut plugin = TextReplace::default();

        assert!(!plugin.wants_request(&crate::testing::head(
            Method::POST,
            "/api/v9/channels/1/messages"
        )));

        add(&mut plugin, "a", "b", false);
        add(&mut plugin, "/c+/g", "d", true);

        assert_eq!(
            run(&mut plugin, LIST, vec![]),
            "1. `a` → `b`\n2. regex `/c+/g` → `d`"
        );
        assert_eq!(
            run(&mut plugin, REMOVE, vec![(NUMBER, json!(1))]),
            "Removed 1. `a` → `b`"
        );
        assert!(run(&mut plugin, REMOVE, vec![(NUMBER, json!(5))]).starts_with("There is no rule"));

        let saved = plugin
            .take_effects()
            .into_iter()
            .rev()
            .find_map(|effect| match effect {
                Effect::Save(document) => Some(document),
                Effect::Notify(_)
                | Effect::Fetch(_)
                | Effect::Gateway(_)
                | Effect::Timer { .. } => None,
            })
            .unwrap();
        let mut relaunched = TextReplace::default();

        relaunched.restore(&saved);

        assert_eq!(run(&mut relaunched, LIST, vec![]), "1. regex `/c+/g` → `d`");
        assert_eq!(sent(&mut relaunched, "ccc c"), json!("d d"));
    }

    #[test]
    fn broken_regexes_are_refused() {
        let mut plugin = TextReplace::default();

        assert!(
            add(&mut plugin, "(unclosed", "x", true)
                .starts_with("That is not a regular expression")
        );
        assert_eq!(
            run(&mut plugin, LIST, vec![]),
            "You have no text replacement rules; add one with /text-replace-add."
        );
    }
}
