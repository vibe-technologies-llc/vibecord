use std::{collections::HashSet, mem};

use vibecord_plugin_api::{
    Dispatch, DispatchFlow, Effect, HookContext, Plugin, PluginMeta, PluginSettings, SettingSpec,
    Snowflake,
};

use crate::{
    message_notice::{self, Names},
    terms,
};

const USERS: &str = "users";
const CREATE: &str = "MESSAGE_CREATE";

static META: PluginMeta = PluginMeta {
    id: "message-notifier",
    name: "Message Notifier",
    description: "Shows a desktop notification for every message from the users you list. \
                  Discord's own notifications still fire.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[],
    chat_commands: &[],
    settings: &[SettingSpec::text(
        USERS,
        "User ids to notify about, separated by commas.",
        "",
    )],
};

#[derive(Default)]
pub struct MessageNotifier {
    users: HashSet<Snowflake>,
    names: Names,
    effects: Vec<Effect>,
}

impl Plugin for MessageNotifier {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn configure(&mut self, settings: &PluginSettings) {
        self.users = terms::ids(settings.text(USERS));
    }

    fn take_effects(&mut self) -> Vec<Effect> {
        mem::take(&mut self.effects)
    }

    fn wants_dispatch(&self, name: &str) -> bool {
        !self.users.is_empty() && (name == CREATE || message_notice::NAME_EVENTS.contains(&name))
    }

    fn on_dispatch(&mut self, context: HookContext<'_>, event: &mut Dispatch) -> DispatchFlow {
        self.names.observe(event);

        if event.is(CREATE)
            && let Some(incoming) = message_notice::incoming(context.session, &event.data)
            && self.users.contains(&incoming.author)
        {
            self.effects
                .push(Effect::Notify(incoming.notice(&self.names)));
        }

        DispatchFlow::Forward
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};
    use vibecord_plugin_api::Session;

    use super::*;
    use crate::testing::{configured, context, notices};

    fn receive(plugin: &mut MessageNotifier, data: Value) {
        let session = Session {
            user_id: Some(Snowflake(1)),
            ..Session::default()
        };

        plugin.on_dispatch(context(&session), &mut Dispatch::new(CREATE, None, data));
    }

    fn from(author: &str) -> Value {
        json!({ "channel_id": "50", "author": { "id": author, "username": "kim" }, "content": "hi" })
    }

    #[test]
    fn a_listed_users_message_gives_a_notice_and_others_stay_silent() {
        let mut plugin = configured(MessageNotifier::default(), json!({ "users": "8, x" }));

        receive(&mut plugin, from("9"));
        receive(&mut plugin, from("1"));
        receive(&mut plugin, json!({ "author": 3 }));

        assert!(notices(&mut plugin).is_empty());

        receive(&mut plugin, from("8"));

        let shown = notices(&mut plugin);

        assert_eq!(shown.len(), 1);
        assert_eq!(
            (shown[0].title.as_str(), shown[0].body.as_str()),
            ("kim", "hi")
        );
    }

    #[test]
    fn nothing_is_watched_without_listed_users() {
        assert!(!MessageNotifier::default().wants_dispatch(CREATE));
    }
}
