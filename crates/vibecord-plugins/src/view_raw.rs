use http::Method;
use serde_json::Value;
use vibecord_plugin_api::{
    ChatCommand, ChatInvocation, CommandReply, Fetch, Fetched, HookContext, Invocation,
    MessageCommand, MessageInvocation, Plugin, PluginMeta, PluginSettings, SettingSpec,
};

use crate::{markdown, target::UNAVAILABLE};

const VIEW_RAW: &str = "View Raw";
const VIEW_JSON: &str = "View JSON";
const VIEW_CHANNEL: &str = "view-raw-channel";
const VIEW_SERVER: &str = "view-raw-server";
const OBJECT_TAG: &str = "object";
const STRIP_SECRETS: &str = "strip_secrets";
const SECRET_WORDS: &[&str] = &[
    "authorization",
    "cookie",
    "email",
    "fingerprint",
    "ip",
    "mfa",
    "password",
    "phone",
    "secret",
    "token",
];

static META: PluginMeta = PluginMeta {
    id: "view-raw",
    name: "View Raw",
    description: "Adds View Raw and View JSON to the Apps menu of every message, and /view-raw-channel and /view-raw-server.",
    authors: &["vibecord"],
    enabled_by_default: true,
    required: false,
    settings: &[SettingSpec::bool(
        STRIP_SECRETS,
        "Leave out fields such as email, phone, token, IP and two-factor ones from the JSON shown.",
        true,
    )],
    message_commands: &[
        MessageCommand {
            name: VIEW_RAW,
            description: "Shows the message's markdown source.",
            icon: None,
        },
        MessageCommand {
            name: VIEW_JSON,
            description: "Shows the message object Discord sent.",
            icon: None,
        },
    ],
    chat_commands: &[
        ChatCommand {
            name: VIEW_CHANNEL,
            description: "Show this channel's object as Discord sends it",
            options: &[],
        },
        ChatCommand {
            name: VIEW_SERVER,
            description: "Show this server's object as Discord sends it",
            options: &[],
        },
    ],
};

pub struct ViewRaw {
    strip_secrets: bool,
}

impl Default for ViewRaw {
    fn default() -> Self {
        Self {
            strip_secrets: true,
        }
    }
}

fn is_secret(key: &str) -> bool {
    key.to_ascii_lowercase()
        .split('_')
        .any(|word| SECRET_WORDS.contains(&word))
}

fn strip(value: &mut Value) {
    match value {
        Value::Object(fields) => {
            fields.retain(|key, _| !is_secret(key));
            fields.values_mut().for_each(strip);
        }

        Value::Array(items) => items.iter_mut().for_each(strip),
        _ => {}
    }
}

impl ViewRaw {
    fn raw(message: &Value) -> String {
        let content = message
            .get("content")
            .and_then(Value::as_str)
            .unwrap_or_default();

        if content.is_empty() {
            return "This message has no text.".to_owned();
        }

        markdown::code_block("", content)
    }

    fn json(&self, object: &Value) -> String {
        let mut shown = object.clone();

        if self.strip_secrets {
            strip(&mut shown);
        }

        let pretty = serde_json::to_string_pretty(&shown).unwrap_or_default();

        markdown::code_block("json", &pretty)
    }
}

impl Plugin for ViewRaw {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn configure(&mut self, settings: &PluginSettings) {
        self.strip_secrets = settings.bool(STRIP_SECRETS);
    }

    fn on_message_command(
        &mut self,
        _context: HookContext<'_>,
        invocation: &MessageInvocation<'_>,
    ) -> CommandReply {
        let Some(message) = invocation.message else {
            return CommandReply::text(UNAVAILABLE);
        };

        CommandReply::text(match invocation.command {
            VIEW_JSON => self.json(message),
            _ => Self::raw(message),
        })
    }

    fn on_chat_command(
        &mut self,
        _context: HookContext<'_>,
        invocation: &ChatInvocation<'_>,
    ) -> CommandReply {
        let route = if invocation.command == VIEW_SERVER {
            let Some(guild) = invocation.guild_id else {
                return CommandReply::text("Run /view-raw-server in a server's channel.");
            };

            format!("/guilds/{guild}")
        } else {
            format!("/channels/{}", invocation.channel_id)
        };

        CommandReply::fetching(vec![Fetch::discord(Method::GET, route).tagged(OBJECT_TAG)])
    }

    fn on_fetched(
        &mut self,
        _context: HookContext<'_>,
        _invocation: Invocation<'_>,
        fetched: &[Fetched],
    ) -> CommandReply {
        CommandReply::text(
            Fetched::tagged(fetched, OBJECT_TAG)
                .and_then(Fetched::success_json)
                .map_or_else(
                    || "Discord did not send it.".to_owned(),
                    |object| self.json(&object),
                ),
        )
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use vibecord_plugin_api::{FetchTarget, Session, Snowflake};

    use super::*;
    use crate::testing::{configured, context, fetched};

    fn invoke(command: &str, message: Option<&Value>) -> String {
        let session = Session::default();

        ViewRaw::default()
            .on_message_command(
                context(&session),
                &MessageInvocation {
                    command,
                    message_id: Snowflake(1),
                    channel_id: Snowflake(2),
                    guild_id: None,
                    message,
                },
            )
            .content
    }

    #[test]
    fn shows_markdown_source_without_breaking_the_block() {
        let message = json!({ "id": "1", "content": "**hi** ```rust\nfn x() {}```" });

        assert_eq!(
            invoke(VIEW_RAW, Some(&message)),
            "```\n**hi** `\u{200b}``rust\nfn x() {}`\u{200b}``\n```"
        );
    }

    #[test]
    fn shows_json_and_explains_missing_messages() {
        let message = json!({ "id": "1" });

        assert_eq!(
            invoke(VIEW_JSON, Some(&message)),
            "```json\n{\n  \"id\": \"1\"\n}\n```"
        );
        assert_eq!(invoke(VIEW_RAW, None), UNAVAILABLE);
        assert_eq!(
            invoke(VIEW_RAW, Some(&json!({ "content": "" }))),
            "This message has no text."
        );
    }

    #[test]
    fn keys_are_sorted_and_secrets_left_out() {
        let message = json!({
            "id": "1",
            "author": { "username": "a", "email": "a@b.c", "mfa_enabled": true },
            "attachments": [{ "upload_token": "t", "filename": "f" }],
            "description": "kept",
        });

        assert_eq!(
            invoke(VIEW_JSON, Some(&message)),
            "```json\n{\n  \"attachments\": [\n    {\n      \"filename\": \"f\"\n    }\n  ],\n  \"author\": {\n    \"username\": \"a\"\n  },\n  \"description\": \"kept\",\n  \"id\": \"1\"\n}\n```"
        );

        let session = Session::default();
        let shown = configured(ViewRaw::default(), json!({ "strip_secrets": false }))
            .on_message_command(
                context(&session),
                &MessageInvocation {
                    command: VIEW_JSON,
                    message_id: Snowflake(1),
                    channel_id: Snowflake(2),
                    guild_id: None,
                    message: Some(&message),
                },
            )
            .content;

        assert!(shown.contains("a@b.c"));
    }

    #[test]
    fn channels_and_servers_are_fetched_and_shown() {
        let session = Session::default();
        let mut plugin = ViewRaw::default();
        let ask = |plugin: &mut ViewRaw, command, guild_id| {
            plugin.on_chat_command(
                context(&session),
                &ChatInvocation {
                    command,
                    channel_id: Snowflake(2),
                    guild_id,
                    options: &[],
                },
            )
        };

        let channel = ask(&mut plugin, VIEW_CHANNEL, None);
        let server = ask(&mut plugin, VIEW_SERVER, Some(Snowflake(3)));

        assert_eq!(
            channel.fetches[0].target,
            FetchTarget::Discord {
                route: "/channels/2".into()
            }
        );
        assert_eq!(
            server.fetches[0].target,
            FetchTarget::Discord {
                route: "/guilds/3".into()
            }
        );
        assert!(ask(&mut plugin, VIEW_SERVER, None).fetches.is_empty());

        let answer = plugin.on_fetched(
            context(&session),
            Invocation::Chat(ChatInvocation {
                command: VIEW_CHANNEL,
                channel_id: Snowflake(2),
                guild_id: None,
                options: &[],
            }),
            &[fetched(channel.fetches[0].clone(), 403)],
        );

        assert_eq!(answer.content, "Discord did not send it.");
    }
}
