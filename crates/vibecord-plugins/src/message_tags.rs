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
const SEND_TAG: &str = "send";
const TAGS_VERSION: u64 = 1;
const MAX_TAGS: usize = 200;
const MAX_NAME_CHARS: usize = 32;
const MAX_CONTENT_CHARS: usize = 2000;
const PREVIEW_CHARS: usize = 60;

static META: PluginMeta = PluginMeta {
    id: "message-tags",
    name: "Message Tags",
    description: "Saves messages under a name with /tag-add and sends them as you with /tag.",
    authors: &["vibecord"],
    enabled_by_default: false,
    message_commands: &[],
    chat_commands: &[
        ChatCommand {
            name: TAG,
            description: "Send a saved tag in this channel as yourself",
            options: &[ChatOption {
                name: NAME,
                description: "The tag's name",
                kind: ChatOptionKind::Text,
                required: true,
            }],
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

                CommandReply::fetching(vec![
                    Fetch::discord(
                        Method::POST,
                        format!("/channels/{}/messages", invocation.channel_id),
                    )
                    .json(json!({ "content": self.tags[index].content }))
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

        CommandReply::text(match result {
            Ok(response) if response.is_success() => format!("Sent the tag `{name}`."),
            Ok(response) => format!(
                "Discord refused the tag `{name}` (HTTP {}).",
                response.status
            ),
            Err(error) => format!("Sending the tag `{name}` failed: {error}."),
        })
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
                Effect::Notify(_) | Effect::Fetch(_) | Effect::Gateway(_) => None,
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

        assert_eq!(answer.content, "Sent the tag `faq`.");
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
