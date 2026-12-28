use std::collections::{HashSet, VecDeque};

use serde_json::{Value, json};
use vibecord_plugin_api::{
    ChatCommand, ChatInvocation, ChatOption, ChatOptionKind, CommandReply, Dispatch, DispatchFlow,
    Effect, HookContext, MessageCommand, MessageInvocation, Plugin, PluginMeta, RequestHead,
    RestResponse, Snowflake,
};

use crate::{carriers, routes};

const TOGGLE: &str = "Hide Attachments";
const HIDDEN_COMMAND: &str = "hidden-attachments";
const SHOW_ALL: &str = "show_all";
const HIDDEN_VERSION: u64 = 1;
const MAX_HIDDEN: usize = 2000;
const HIDDEN_FIELDS: &[&str] = &["attachments", "embeds"];
const SUPPRESS_EMBEDS: u64 = 1 << 2;
const UNAVAILABLE: &str =
    "Discord no longer has this message (it was deleted, or fetching it failed).";

static META: PluginMeta = PluginMeta {
    id: "hide-attachments",
    name: "Hide Attachments",
    description: "Adds Hide Attachments to the Apps menu, which hides a message's files and embeds until you use it again, also after Discord restarts.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[MessageCommand {
        name: TOGGLE,
        description: "Hides or shows the message's files and embeds.",
        icon: None,
    }],
    chat_commands: &[ChatCommand {
        name: HIDDEN_COMMAND,
        description: "Say how many messages have their files hidden, or show them all",
        options: &[ChatOption {
            name: SHOW_ALL,
            description: "Show every hidden message again",
            kind: ChatOptionKind::Bool,
            required: false,
        }],
    }],
    settings: &[],
};

#[derive(Default)]
pub struct HideAttachments {
    hidden: HashSet<Snowflake>,
    order: VecDeque<Snowflake>,
    pending: Vec<Effect>,
}

fn strip(message: &mut Value) {
    if let Some(message) = message.as_object_mut() {
        for field in HIDDEN_FIELDS {
            if message.contains_key(*field) {
                message.insert((*field).to_owned(), json!([]));
            }
        }

        let flags = message.get("flags").and_then(Value::as_u64).unwrap_or(0);

        message.insert("flags".to_owned(), json!(flags | SUPPRESS_EMBEDS));
    }
}

impl HideAttachments {
    fn save(&mut self) {
        self.pending.push(Effect::Save(json!({
            "version": HIDDEN_VERSION,
            "hidden": self.order.iter().map(|id| id.json()).collect::<Vec<_>>(),
        })));
    }

    fn hide(&mut self, id: Snowflake) {
        if self.hidden.insert(id) {
            self.order.push_back(id);
        }

        while self.order.len() > MAX_HIDDEN {
            if let Some(oldest) = self.order.pop_front() {
                self.hidden.remove(&oldest);
            }
        }
    }

    fn strip_if_hidden(&self, message: &mut Value) {
        if Snowflake::field(message, "id").is_some_and(|id| self.hidden.contains(&id)) {
            strip(message);
        }
    }
}

impl Plugin for HideAttachments {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn restore(&mut self, saved: &Value) {
        if saved.get("version").and_then(Value::as_u64) != Some(HIDDEN_VERSION) {
            return;
        }

        for id in saved
            .get("hidden")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Snowflake::from_json)
        {
            self.hide(id);
        }
    }

    fn take_effects(&mut self) -> Vec<Effect> {
        std::mem::take(&mut self.pending)
    }

    fn wants_dispatch(&self, name: &str) -> bool {
        !self.hidden.is_empty() && matches!(name, "MESSAGE_CREATE" | "MESSAGE_UPDATE")
    }

    fn on_dispatch(&mut self, _context: HookContext<'_>, event: &mut Dispatch) -> DispatchFlow {
        self.strip_if_hidden(&mut event.data);

        DispatchFlow::Forward
    }

    fn wants_response(&self, head: &RequestHead) -> bool {
        !self.hidden.is_empty() && routes::is_message_list(head)
    }

    fn on_response(
        &mut self,
        _context: HookContext<'_>,
        _head: &RequestHead,
        response: &mut RestResponse,
    ) {
        for message in carriers::page_messages(response) {
            self.strip_if_hidden(message);
        }
    }

    fn on_chat_command(
        &mut self,
        _context: HookContext<'_>,
        invocation: &ChatInvocation<'_>,
    ) -> CommandReply {
        let hidden = self.order.len();
        let messages = if hidden == 1 { "message" } else { "messages" };

        if invocation.bool(SHOW_ALL) != Some(true) {
            return CommandReply::text(format!(
                "{hidden} {messages} with files and embeds hidden."
            ));
        }

        self.hidden.clear();
        self.order.clear();
        self.save();

        CommandReply::text(format!(
            "Showing {hidden} {messages} again; files and embeds come back when their channel is next loaded."
        ))
    }

    fn on_message_command(
        &mut self,
        _context: HookContext<'_>,
        invocation: &MessageInvocation<'_>,
    ) -> CommandReply {
        let Some(mut message) = invocation.message.cloned() else {
            return CommandReply::text(UNAVAILABLE);
        };

        let id = invocation.message_id;
        let now_hidden = if self.hidden.remove(&id) {
            self.order.retain(|kept| *kept != id);
            false
        } else {
            self.hide(id);
            true
        };

        self.save();

        if now_hidden {
            strip(&mut message);
        }

        message["channel_id"] = invocation.channel_id.json();

        if let Some(guild) = invocation.guild_id {
            message["guild_id"] = guild.json();
        }

        CommandReply::quiet().with_dispatch(Dispatch::new("MESSAGE_UPDATE", None, message))
    }
}

#[cfg(test)]
mod tests {
    use http::Method;
    use vibecord_plugin_api::Session;

    use super::*;
    use crate::testing::{context, head, saved};

    fn message() -> Value {
        json!({
            "id": "9",
            "channel_id": "50",
            "content": "look",
            "attachments": [{ "filename": "a.png" }],
            "embeds": [{ "title": "link" }],
        })
    }

    fn toggle(plugin: &mut HideAttachments, message: &Value) -> CommandReply {
        let session = Session::default();

        plugin.on_message_command(
            context(&session),
            &MessageInvocation {
                command: TOGGLE,
                message_id: Snowflake(9),
                channel_id: Snowflake(50),
                guild_id: Some(Snowflake(60)),
                message: Some(message),
            },
        )
    }

    #[test]
    fn toggling_hides_then_shows_and_pushes_the_change() {
        let mut plugin = HideAttachments::default();

        let hidden = toggle(&mut plugin, &message());

        assert_eq!(hidden.dispatches[0].data["attachments"], json!([]));
        assert_eq!(hidden.dispatches[0].data["embeds"], json!([]));
        assert_eq!(hidden.dispatches[0].data["guild_id"], json!("60"));
        assert_eq!(hidden.dispatches[0].data["flags"], json!(SUPPRESS_EMBEDS));

        let shown = toggle(&mut plugin, &message());

        assert_eq!(
            shown.dispatches[0].data["attachments"],
            json!([{ "filename": "a.png" }])
        );
        assert!(plugin.hidden.is_empty());
    }

    #[test]
    fn hidden_messages_stay_hidden_in_events_pages_and_after_a_relaunch() {
        let session = Session::default();
        let mut plugin = HideAttachments::default();

        toggle(&mut plugin, &message());

        let saved = saved(&mut plugin).unwrap();
        let mut relaunched = HideAttachments::default();

        relaunched.restore(&saved);

        let mut update = Dispatch::new("MESSAGE_UPDATE", Some(1), message());

        assert!(relaunched.wants_dispatch("MESSAGE_UPDATE"));

        relaunched.on_dispatch(context(&session), &mut update);

        assert_eq!(update.data["attachments"], json!([]));
        assert_eq!(update.data["flags"], json!(SUPPRESS_EMBEDS));

        let listing = head(Method::GET, "/api/v9/channels/50/messages");
        let mut response = RestResponse {
            status: 200,
            body: Some(json!([message(), { "id": "10", "attachments": [{}] }])),
        };

        relaunched.on_response(context(&session), &listing, &mut response);

        let page = response.body.unwrap();

        assert_eq!(page[0]["embeds"], json!([]));
        assert_eq!(page[1]["attachments"], json!([{}]));
    }

    #[test]
    fn nothing_is_watched_while_nothing_is_hidden() {
        let plugin = HideAttachments::default();

        assert!(!plugin.wants_dispatch("MESSAGE_CREATE"));
        assert!(!plugin.wants_response(&head(Method::GET, "/api/v9/channels/50/messages")));
    }

    fn ask(plugin: &mut HideAttachments, options: &[(String, Value)]) -> String {
        let session = Session::default();

        plugin
            .on_chat_command(
                context(&session),
                &ChatInvocation {
                    command: HIDDEN_COMMAND,
                    channel_id: Snowflake(50),
                    guild_id: None,
                    options,
                },
            )
            .content
    }

    #[test]
    fn the_command_counts_and_can_empty_the_saved_list() {
        let mut plugin = HideAttachments::default();

        toggle(&mut plugin, &message());
        saved(&mut plugin);

        assert_eq!(
            ask(&mut plugin, &[]),
            "1 message with files and embeds hidden."
        );
        assert_eq!(saved(&mut plugin), None);
        assert!(ask(&mut plugin, &[(SHOW_ALL.to_owned(), json!(true))]).starts_with("Showing 1"));

        let document = saved(&mut plugin).unwrap();

        assert_eq!(document["hidden"], json!([]));
        assert!(!plugin.wants_dispatch("MESSAGE_CREATE"));
    }
}
