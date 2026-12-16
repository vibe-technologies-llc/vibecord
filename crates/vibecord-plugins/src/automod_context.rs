use http::Method;
use serde_json::Value;
use vibecord_plugin_api::{
    CommandReply, Fetch, Fetched, HookContext, Invocation, MessageCommand, MessageInvocation,
    Plugin, PluginMeta, Snowflake,
};
use vibecord_surface::Surface;

use crate::markdown::readable_mentions;

const AUTOMOD_CONTEXT: &str = "AutoMod Context";
const CONTEXT_TAG: &str = "context";
const AUTO_MODERATION_ACTION: u64 = 24;
const CONTEXT_MESSAGES: usize = 5;
const MAX_LINE_CHARS: usize = 200;
const UNAVAILABLE: &str =
    "Discord no longer has this message (it was deleted, or fetching it failed).";

static META: PluginMeta = PluginMeta {
    id: "automod-context",
    name: "AutoMod Context",
    description: "Adds AutoMod Context to the Apps menu: on an AutoMod alert, the messages that came just before the blocked one, and a link to that point in the channel.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[MessageCommand {
        name: AUTOMOD_CONTEXT,
        description: "Shows what was said around an AutoMod alert.",
        icon: None,
    }],
    chat_commands: &[],
    settings: &[],
};

pub struct AutomodContext {
    link_host: String,
}

struct Alert {
    guild: Snowflake,
    channel: Snowflake,
    at: Snowflake,
}

fn alert_of(invocation: &MessageInvocation<'_>) -> Result<Alert, &'static str> {
    let message = invocation.message.ok_or(UNAVAILABLE)?;

    if message.get("type").and_then(Value::as_u64) != Some(AUTO_MODERATION_ACTION) {
        return Err("This is not an AutoMod alert.");
    }

    let channel = message
        .get("embeds")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .flat_map(|embed| {
            embed
                .get("fields")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
        })
        .find(|field| field.get("name").and_then(Value::as_str) == Some("channel_id"))
        .and_then(|field| field.get("value")?.as_str()?.parse().ok())
        .ok_or("The alert does not name the channel it happened in.")?;
    let guild = invocation
        .guild_id
        .ok_or("AutoMod alerts only exist in servers.")?;

    Ok(Alert {
        guild,
        channel,
        at: invocation.message_id,
    })
}

fn line(message: &Value) -> String {
    let author = message.get("author");
    let name = author
        .and_then(|author| {
            author
                .get("global_name")
                .and_then(Value::as_str)
                .filter(|name| !name.is_empty())
                .or_else(|| author.get("username").and_then(Value::as_str))
        })
        .unwrap_or("Unknown user");
    let content = readable_mentions(
        message
            .get("content")
            .and_then(Value::as_str)
            .unwrap_or_default(),
        message,
    );
    let flat = content.split_whitespace().collect::<Vec<_>>().join(" ");
    let shown: String = flat.chars().take(MAX_LINE_CHARS).collect();

    let cut = if shown.len() < flat.len() { "…" } else { "" };
    let text = if shown.is_empty() {
        "(no text)".to_owned()
    } else {
        shown
    };

    format!("**{}:** {text}{cut}", name.replace('*', ""))
}

impl AutomodContext {
    pub fn new(surface: &Surface) -> Self {
        Self {
            link_host: surface.links.canonical.clone(),
        }
    }
}

impl Plugin for AutomodContext {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn on_message_command(
        &mut self,
        _context: HookContext<'_>,
        invocation: &MessageInvocation<'_>,
    ) -> CommandReply {
        match alert_of(invocation) {
            Ok(alert) => CommandReply::fetching(vec![
                Fetch::discord(
                    Method::GET,
                    format!(
                        "/channels/{}/messages?before={}&limit={CONTEXT_MESSAGES}",
                        alert.channel, alert.at
                    ),
                )
                .tagged(CONTEXT_TAG),
            ]),
            Err(reason) => CommandReply::text(reason),
        }
    }

    fn on_fetched(
        &mut self,
        _context: HookContext<'_>,
        invocation: Invocation<'_>,
        fetched: &[Fetched],
    ) -> CommandReply {
        let Invocation::Message(invocation) = invocation else {
            return CommandReply::text(UNAVAILABLE);
        };
        let alert = match alert_of(&invocation) {
            Ok(alert) => alert,
            Err(reason) => return CommandReply::text(reason),
        };

        let link = format!(
            "https://{}/channels/{}/{}/{}",
            self.link_host, alert.guild, alert.channel, alert.at
        );
        let mut lines = vec![format!(
            "**Before the alert in <#{}>** · [jump there](<{link}>)",
            alert.channel
        )];

        match Fetched::tagged(fetched, CONTEXT_TAG).and_then(Fetched::response) {
            Some(response) if response.is_success() => {
                let mut page = response
                    .json()
                    .and_then(|page| page.as_array().cloned())
                    .unwrap_or_default();

                page.reverse();

                if page.is_empty() {
                    lines.push("-# Nothing was said there before it.".to_owned());
                }

                lines.extend(page.iter().map(line));
            }

            _ => lines.push("-# Discord did not let you read that channel.".to_owned()),
        }

        CommandReply::text(lines.join("\n"))
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use vibecord_plugin_api::{FetchResponse, FetchTarget, Session};

    use super::*;
    use crate::testing::context;

    fn alert() -> Value {
        json!({
            "id": "900",
            "type": 24,
            "author": { "id": "7", "username": "offender" },
            "content": "blocked words",
            "embeds": [{
                "type": "auto_moderation_message",
                "fields": [
                    { "name": "rule_name", "value": "No slurs" },
                    { "name": "channel_id", "value": "40" },
                ],
            }],
        })
    }

    fn invocation(message: &Value) -> MessageInvocation<'_> {
        MessageInvocation {
            command: AUTOMOD_CONTEXT,
            message_id: Snowflake(900),
            channel_id: Snowflake(41),
            guild_id: Some(Snowflake(1)),
            message: Some(message),
        }
    }

    #[test]
    fn the_messages_before_an_alert_are_shown_oldest_first() {
        let session = Session::default();
        let message = alert();
        let mut plugin = AutomodContext::new(&Surface::default());

        let asked = plugin.on_message_command(context(&session), &invocation(&message));

        assert_eq!(
            asked.fetches[0].target,
            FetchTarget::Discord {
                route: "/channels/40/messages?before=900&limit=5".into()
            }
        );

        let page = json!([
            { "id": "899", "author": { "id": "8", "username": "b", "global_name": "Bee" }, "content": "second\nline" },
            { "id": "898", "author": { "id": "9", "username": "a" }, "content": "" },
        ]);
        let fetched = [Fetched {
            fetch: asked.fetches[0].clone(),
            result: Ok(FetchResponse {
                status: 200,
                content_type: Some("application/json".into()),
                body: page.to_string().into_bytes(),
            }),
        }];

        let reply = plugin.on_fetched(
            context(&session),
            Invocation::Message(invocation(&message)),
            &fetched,
        );

        assert_eq!(
            reply.content,
            "**Before the alert in <#40>** · [jump there](<https://discord.com/channels/1/40/900>)\n**a:** (no text)\n**Bee:** second line"
        );
    }

    #[test]
    fn other_messages_are_refused() {
        let session = Session::default();
        let message = json!({ "id": "900", "type": 0, "content": "hi" });

        let reply = AutomodContext::new(&Surface::default())
            .on_message_command(context(&session), &invocation(&message));

        assert_eq!(reply.content, "This is not an AutoMod alert.");
    }
}
