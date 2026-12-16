use http::Method;
use serde_json::{Value, json};
use vibecord_plugin_api::{
    ChatCommand, ChatInvocation, ChatOption, ChatOptionKind, CommandReply, Effect, Fetch, Fetched,
    HookContext, Invocation, Plugin, PluginMeta,
};

use crate::markdown;

const TAG: &str = "tag";
const ADD: &str = "tag-add";
const REMOVE: &str = "tag-remove";
const LIST: &str = "tag-list";
const NAME: &str = "name";
const CONTENT: &str = "content";
const VALUES: &str = "values";
const EPHEMERAL: &str = "ephemeral";
const OPENER: &str = "{{";
const CLOSER: &str = "}}";
const SEND_TAG: &str = "send";
const TAGS_VERSION: u64 = 1;
const MAX_TAGS: usize = 200;
const MAX_NAME_CHARS: usize = 32;
const MAX_CONTENT_CHARS: usize = 2000;
const PREVIEW_CHARS: usize = 60;

static META: PluginMeta = PluginMeta {
    id: "message-tags",
    name: "Message Tags",
    description: "Saves messages under a name with /tag-add and sends them as you with /tag; {{name}} or {{name=default}} in a tag is filled from /tag's values.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[],
    chat_commands: &[
        ChatCommand {
            name: TAG,
            description: "Send a saved tag in this channel as yourself",
            options: &[
                ChatOption {
                    name: NAME,
                    description: "The tag's name",
                    kind: ChatOptionKind::Text,
                    required: true,
                },
                ChatOption {
                    name: VALUES,
                    description: "Its {{placeholders}}, as name=value separated by semicolons",
                    kind: ChatOptionKind::Text,
                    required: false,
                },
                ChatOption {
                    name: EPHEMERAL,
                    description: "Show it only to you instead of sending it",
                    kind: ChatOptionKind::Bool,
                    required: false,
                },
            ],
        },
        ChatCommand {
            name: ADD,
            description: "Save a message as a tag, or replace the tag of that name",
            options: &[
                ChatOption {
                    name: NAME,
                    description: "Name to send it by",
                    kind: ChatOptionKind::Text,
                    required: true,
                },
                ChatOption {
                    name: CONTENT,
                    description: "The message",
                    kind: ChatOptionKind::Text,
                    required: true,
                },
            ],
        },
        ChatCommand {
            name: REMOVE,
            description: "Delete a saved tag",
            options: &[ChatOption {
                name: NAME,
                description: "The tag's name",
                kind: ChatOptionKind::Text,
                required: true,
            }],
        },
        ChatCommand {
            name: LIST,
            description: "List your saved tags",
            options: &[],
        },
    ],
    settings: &[],
};

#[derive(Clone, Debug, PartialEq, Eq)]
struct Tag {
    name: String,
    content: String,
}

#[derive(Default)]
pub struct MessageTags {
    tags: Vec<Tag>,
    pending: Vec<Effect>,
}

fn normalized_name(name: &str) -> String {
    name.trim().to_lowercase()
}

fn values(given: &str) -> Vec<(String, String)> {
    given
        .split(';')
        .filter_map(|pair| {
            let (name, value) = pair.split_once('=')?;

            Some((normalized_name(name), value.trim().to_owned()))
        })
        .filter(|(name, _)| !name.is_empty())
        .collect()
}

fn filled(content: &str, given: &[(String, String)]) -> String {
    let mut out = String::with_capacity(content.len());
    let mut rest = content;

    while let Some(start) = rest.find(OPENER) {
        let Some(length) = rest[start + OPENER.len()..].find(CLOSER) else {
            break;
        };
        let inner = &rest[start + OPENER.len()..start + OPENER.len() + length];
        let (name, default) = match inner.split_once('=') {
            Some((name, default)) => (normalized_name(name), Some(default.trim())),
            None => (normalized_name(inner), None),
        };

        let value = given
            .iter()
            .find(|(given_name, _)| *given_name == name)
            .map(|(_, value)| value.as_str())
            .or(default);

        out.push_str(&rest[..start]);

        match value {
            Some(value) if !name.is_empty() => out.push_str(value),
            _ => out.push_str(&rest[start..start + OPENER.len() + length + CLOSER.len()]),
        }

        rest = &rest[start + OPENER.len() + length + CLOSER.len()..];
    }

    out.push_str(rest);
    out.replace("\\n", "\n")
}

impl MessageTags {
    fn save(&mut self) {
        self.pending.push(Effect::Save(json!({
            "version": TAGS_VERSION,
            "tags": self.tags.iter().map(|tag| json!({
                "name": tag.name,
                "content": tag.content,
            })).collect::<Vec<_>>(),
        })));
    }

    fn find(&self, name: &str) -> Option<usize> {
        let wanted = normalized_name(name);

        self.tags.iter().position(|tag| tag.name == wanted)
    }

    fn add(&mut self, invocation: &ChatInvocation<'_>) -> String {
        let name = normalized_name(invocation.text(NAME).unwrap_or_default());
        let content = invocation.text(CONTENT).unwrap_or_default().to_owned();

        if name.is_empty() || name.chars().count() > MAX_NAME_CHARS {
            return format!("A tag name has 1 to {MAX_NAME_CHARS} characters.");
        }

        if content.trim().is_empty() || content.chars().count() > MAX_CONTENT_CHARS {
            return format!("A tag holds 1 to {MAX_CONTENT_CHARS} characters.");
        }

        let replaced = match self.find(&name) {
            Some(index) => {
                self.tags[index].content = content;
                true
            }

            None if self.tags.len() >= MAX_TAGS => {
                return format!("Message Tags keeps at most {MAX_TAGS} tags; remove one first.");
            }

            None => {
                self.tags.push(Tag {
                    name: name.clone(),
                    content,
                });
                false
            }
        };

        self.save();

        if replaced {
            format!("Replaced the tag `{name}`.")
        } else {
            format!("Saved the tag `{name}`; send it with `/tag {name}`.")
        }
    }

    fn remove(&mut self, invocation: &ChatInvocation<'_>) -> String {
        let Some(index) = self.find(invocation.text(NAME).unwrap_or_default()) else {
            return "There is no tag by that name; see /tag-list.".to_owned();
        };

        let removed = self.tags.remove(index);

        self.save();

        format!("Deleted the tag `{}`.", removed.name)
    }

    fn list(&self) -> String {
        if self.tags.is_empty() {
            return "You have no tags; save one with /tag-add.".to_owned();
        }

        self.tags
            .iter()
            .map(|tag| {
                let first_line = tag.content.lines().next().unwrap_or_default();
                let mut preview: String = first_line.chars().take(PREVIEW_CHARS).collect();

                if preview.len() < tag.content.len() {
                    preview.push('…');
                }

                format!("`{}` {}", tag.name, markdown::escape_fences(&preview))
            })
            .collect::<Vec<_>>()
            .join("\n")
    }
}

impl Plugin for MessageTags {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn syncs_saved_state(&self) -> bool {
        true
    }

    fn restore(&mut self, saved: &Value) {
        if saved.get("version").and_then(Value::as_u64) != Some(TAGS_VERSION) {
            return;
        }

        self.tags = saved
            .get("tags")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|tag| {
                Some(Tag {
                    name: normalized_name(tag.get("name")?.as_str()?),
                    content: tag.get("content")?.as_str()?.to_owned(),
                })
            })
            .take(MAX_TAGS)
            .collect();
    }

    fn take_effects(&mut self) -> Vec<Effect> {
        std::mem::take(&mut self.pending)
    }

    fn on_chat_command(
        &mut self,
        _context: HookContext<'_>,
        invocation: &ChatInvocation<'_>,
    ) -> CommandReply {
        match invocation.command {
            TAG => {
                let Some(index) = self.find(invocation.text(NAME).unwrap_or_default()) else {
                    return CommandReply::text("There is no tag by that name; see /tag-list.");
                };

                let content = filled(
                    &self.tags[index].content,
                    &values(invocation.text(VALUES).unwrap_or_default()),
                );

                if invocation.bool(EPHEMERAL) == Some(true) {
                    return CommandReply::text(content);
                }

                CommandReply::fetching(vec![
                    Fetch::discord(
                        Method::POST,
                        format!("/channels/{}/messages", invocation.channel_id),
                    )
                    .json(json!({ "content": content }))
                    .tagged(SEND_TAG),
                ])
            }

            ADD => CommandReply::text(self.add(invocation)),
            REMOVE => CommandReply::text(self.remove(invocation)),
            _ => CommandReply::text(self.list()),
        }
    }

    fn on_fetched(
        &mut self,
        _context: HookContext<'_>,
        invocation: Invocation<'_>,
        fetched: &[Fetched],
    ) -> CommandReply {
        let name = match invocation {
            Invocation::Chat(invocation) => {
                normalized_name(invocation.text(NAME).unwrap_or_default())
            }

            Invocation::Message(_) => String::new(),
        };

        let Some(result) = Fetched::tagged(fetched, SEND_TAG).map(|fetched| &fetched.result) else {
            return CommandReply::text("The tag was never sent.");
        };

        match result {
            Ok(response) if response.is_success() => CommandReply::quiet(),
            Ok(response) => CommandReply::text(format!(
                "Discord refused the tag `{name}` (HTTP {}).",
                response.status
            )),
            Err(error) => CommandReply::text(format!("Sending the tag `{name}` failed: {error}.")),
        }
    }
}

#[cfg(test)]
mod tests {
    use vibecord_plugin_api::{FetchResponse, FetchTarget, Session, Snowflake};

    use super::*;
    use crate::testing::context;

    fn invocation<'a>(command: &'a str, options: &'a [(String, Value)]) -> ChatInvocation<'a> {
        ChatInvocation {
            command,
            channel_id: Snowflake(50),
            guild_id: None,
            options,
        }
    }

    fn run(plugin: &mut MessageTags, command: &str, options: &[(&str, &str)]) -> CommandReply {
        let session = Session::default();
        let options: Vec<(String, Value)> = options
            .iter()
            .map(|(name, value)| ((*name).to_owned(), json!(value)))
            .collect();

        plugin.on_chat_command(context(&session), &invocation(command, &options))
    }

    #[test]
    fn placeholders_take_values_then_defaults() {
        let given = values("Who = Ana; mood=great;bad pair");

        assert_eq!(
            filled(
                "Hi {{who}}, I feel {{MOOD=ok}} at {{place=home}}{{gone}}\\nbye {{",
                &given
            ),
            "Hi Ana, I feel great at home{{gone}}\nbye {{"
        );
    }

    #[test]
    fn an_ephemeral_tag_is_shown_filled_instead_of_sent() {
        let mut plugin = MessageTags::default();
        let session = Session::default();
        let options = [
            (NAME.to_owned(), json!("hi")),
            (VALUES.to_owned(), json!("who=Ana")),
            (EPHEMERAL.to_owned(), json!(true)),
        ];

        run(
            &mut plugin,
            ADD,
            &[(NAME, "hi"), (CONTENT, "hello {{who}}")],
        );

        let reply = plugin.on_chat_command(context(&session), &invocation(TAG, &options));

        assert_eq!(reply.content, "hello Ana");
        assert!(reply.fetches.is_empty());
    }

    #[test]
    fn tags_are_saved_listed_replaced_and_removed() {
        let mut plugin = MessageTags::default();

        assert_eq!(
            run(
                &mut plugin,
                ADD,
                &[(NAME, "Greeting"), (CONTENT, "hello there\nfriend")]
            )
            .content,
            "Saved the tag `greeting`; send it with `/tag greeting`."
        );
        assert_eq!(
            run(&mut plugin, ADD, &[(NAME, "greeting"), (CONTENT, "hi")]).content,
            "Replaced the tag `greeting`."
        );

        run(
            &mut plugin,
            ADD,
            &[(NAME, "faq"), (CONTENT, "read the pins")],
        );

        assert_eq!(
            run(&mut plugin, LIST, &[]).content,
            "`greeting` hi\n`faq` read the pins"
        );
        assert_eq!(
            run(&mut plugin, REMOVE, &[(NAME, "FAQ")]).content,
            "Deleted the tag `faq`."
        );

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
        let mut relaunched = MessageTags::default();

        relaunched.restore(&saved);

        assert_eq!(run(&mut relaunched, LIST, &[]).content, "`greeting` hi");
    }

    #[test]
    fn sending_a_tag_posts_it_in_the_channel() {
        let session = Session::default();
        let mut plugin = MessageTags::default();

        run(
            &mut plugin,
            ADD,
            &[(NAME, "faq"), (CONTENT, "read the pins")],
        );

        let reply = run(&mut plugin, TAG, &[(NAME, "Faq")]);

        assert_eq!(reply.fetches[0].method, Method::POST);
        assert_eq!(
            reply.fetches[0].target,
            FetchTarget::Discord {
                route: "/channels/50/messages".into()
            }
        );
        assert_eq!(
            reply.fetches[0].body,
            Some(json!({ "content": "read the pins" }))
        );

        let options = vec![(NAME.to_owned(), json!("faq"))];
        let answer = plugin.on_fetched(
            context(&session),
            Invocation::Chat(invocation(TAG, &options)),
            &[Fetched {
                fetch: reply.fetches[0].clone(),
                result: Ok(FetchResponse {
                    status: 200,
                    content_type: None,
                    body: Vec::new(),
                }),
            }],
        );

        assert_eq!(answer, CommandReply::quiet());
        assert_eq!(
            run(&mut plugin, TAG, &[(NAME, "missing")]).content,
            "There is no tag by that name; see /tag-list."
        );
    }

    #[test]
    fn names_and_contents_are_bounded() {
        let mut plugin = MessageTags::default();

        assert!(
            run(&mut plugin, ADD, &[(NAME, " "), (CONTENT, "x")])
                .content
                .starts_with("A tag name")
        );
        assert!(
            run(
                &mut plugin,
                ADD,
                &[(NAME, "x"), (CONTENT, &"y".repeat(2001))]
            )
            .content
            .starts_with("A tag holds")
        );
    }
}
