use vibecord_plugin_api::{Dispatch, DispatchFlow, HookContext, Plugin, PluginMeta, Snowflake};

static META: PluginMeta = PluginMeta {
    id: "no-blocked-messages",
    name: "No Blocked Messages",
    description: "Hides messages from blocked users entirely instead of collapsing them.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[],
    chat_commands: &[],
    settings: &[],
};

pub struct NoBlockedMessages;

impl Plugin for NoBlockedMessages {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn wants_dispatch(&self, name: &str) -> bool {
        matches!(name, "MESSAGE_CREATE" | "MESSAGE_UPDATE")
    }

    fn on_dispatch(&mut self, context: HookContext<'_>, event: &mut Dispatch) -> DispatchFlow {
        let author = event
            .data
            .get("author")
            .and_then(|author| Snowflake::field(author, "id"));

        match author {
            Some(author) if context.session.blocked_users.contains(&author) => DispatchFlow::Drop,
            _ => DispatchFlow::Forward,
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use vibecord_plugin_api::Session;

    use super::*;
    use crate::testing::context;

    #[test]
    fn drops_only_blocked_authors() {
        let mut session = Session::default();

        session.blocked_users.insert(Snowflake(7));

        let mut plugin = NoBlockedMessages;

        let mut blocked = Dispatch::new(
            "MESSAGE_CREATE",
            Some(3),
            json!({ "author": { "id": "7" } }),
        );
        let mut friend = Dispatch::new(
            "MESSAGE_CREATE",
            Some(4),
            json!({ "author": { "id": "8" } }),
        );

        assert_eq!(
            plugin.on_dispatch(context(&session), &mut blocked),
            DispatchFlow::Drop
        );
        assert_eq!(
            plugin.on_dispatch(context(&session), &mut friend),
            DispatchFlow::Forward
        );
    }
}
