use std::collections::HashSet;

use serde_json::{Value, json};
use vibecord_plugin_api::{
    Dispatch, DispatchFlow, HookContext, Plugin, PluginMeta, PluginSettings, SettingSpec, Snowflake,
};

use crate::{carriers, terms};

const MODE: &str = "mode";
const ALWAYS: &str = "always";
const NEVER: &str = "never";
const EXCEPT: &str = "except";

static META: PluginMeta = PluginMeta {
    id: "reply-ping-control",
    name: "Reply Ping Control",
    description: "Decides whether replies to your messages ping you, whatever the sender chose.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[],
    chat_commands: &[],
    settings: &[
        SettingSpec::choice(
            MODE,
            "What a reply to your message does.",
            NEVER,
            &[(ALWAYS, "Always ping"), (NEVER, "Never ping")],
        ),
        SettingSpec::text(
            EXCEPT,
            "Ids of people who get the opposite, separated by commas.",
            "",
        ),
    ],
};

#[derive(Default)]
pub struct ReplyPingControl {
    always: bool,
    except: HashSet<Snowflake>,
}

fn mentions_in_text(message: &Value, user: Snowflake) -> bool {
    message
        .get("content")
        .and_then(Value::as_str)
        .is_some_and(|content| {
            content.contains(&format!("<@{user}>")) || content.contains(&format!("<@!{user}>"))
        })
}

impl ReplyPingControl {
    fn apply(&self, context: HookContext<'_>, message: &mut Value) {
        let Some(own) = context.session.user_id else {
            return;
        };
        let Some(author) = carriers::author_of(message).filter(|author| *author != own) else {
            return;
        };
        let replies_to_self = message
            .get("referenced_message")
            .and_then(carriers::author_of)
            == Some(own);

        if !replies_to_self {
            return;
        }

        let ping = self.always != self.except.contains(&author);
        let typed = mentions_in_text(message, own);
        let Some(mentions) = message.get_mut("mentions").and_then(Value::as_array_mut) else {
            return;
        };
        let listed = mentions
            .iter()
            .any(|mentioned| Snowflake::field(mentioned, "id") == Some(own));

        if ping && !listed {
            mentions.push(
                context
                    .session
                    .user
                    .clone()
                    .unwrap_or_else(|| json!({ "id": own.json() })),
            );
        } else if !ping && !typed {
            mentions.retain(|mentioned| Snowflake::field(mentioned, "id") != Some(own));
        }
    }
}

impl Plugin for ReplyPingControl {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn configure(&mut self, settings: &PluginSettings) {
        self.always = settings.text(MODE) == ALWAYS;
        self.except = terms::ids(settings.text(EXCEPT));
    }

    fn wants_dispatch(&self, name: &str) -> bool {
        carriers::is_message_event(name)
    }

    fn on_dispatch(&mut self, context: HookContext<'_>, event: &mut Dispatch) -> DispatchFlow {
        self.apply(context, &mut event.data);

        DispatchFlow::Forward
    }
}

#[cfg(test)]
mod tests {
    use vibecord_plugin_api::Session;

    use super::*;
    use crate::testing::{configured, context};

    fn run(plugin: &mut ReplyPingControl, data: Value) -> Value {
        let session = Session {
            user_id: Some(Snowflake(1)),
            user: Some(json!({ "id": "1", "username": "me" })),
            ..Session::default()
        };
        let mut event = Dispatch::new("MESSAGE_CREATE", Some(1), data);

        plugin.on_dispatch(context(&session), &mut event);

        let once = event.data.clone();

        plugin.on_dispatch(context(&session), &mut event);

        assert_eq!(once, event.data);

        once
    }

    fn reply(author: &str, mentioned: bool, content: &str) -> Value {
        let mentions = if mentioned {
            json!([{ "id": "1" }])
        } else {
            json!([])
        };

        json!({
            "author": { "id": author },
            "content": content,
            "mentions": mentions,
            "referenced_message": { "author": { "id": "1" } },
        })
    }

    fn pings(message: &Value) -> usize {
        message["mentions"].as_array().unwrap().len()
    }

    #[test]
    fn never_removes_the_ping_except_for_listed_and_typed_mentions() {
        let mut plugin = configured(ReplyPingControl::default(), json!({ "except": "5" }));

        assert_eq!(pings(&run(&mut plugin, reply("2", true, "hi"))), 0);
        assert_eq!(pings(&run(&mut plugin, reply("5", false, "hi"))), 1);
        assert_eq!(pings(&run(&mut plugin, reply("2", true, "<@1> hi"))), 1);
    }

    #[test]
    fn always_adds_the_ping_except_for_listed_people() {
        let mut plugin = configured(
            ReplyPingControl::default(),
            json!({ "mode": "always", "except": "5" }),
        );

        assert_eq!(pings(&run(&mut plugin, reply("2", false, "hi"))), 1);
        assert_eq!(pings(&run(&mut plugin, reply("5", true, "hi"))), 0);
    }

    #[test]
    fn own_replies_other_replies_and_odd_shapes_are_left_alone() {
        let mut plugin = ReplyPingControl::default();
        let mut elsewhere = reply("2", true, "hi");

        elsewhere["referenced_message"] = json!({ "author": { "id": "3" } });

        for message in [reply("1", true, "hi"), elsewhere, json!({ "mentions": 3 })] {
            assert_eq!(run(&mut plugin, message.clone()), message);
        }
    }
}
