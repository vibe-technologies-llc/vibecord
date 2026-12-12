use serde_json::Value;
use vibecord_plugin_api::{Dispatch, DispatchFlow, HookContext, Plugin, PluginMeta};

use crate::routes;

const STAFF_FLAG: u64 = 1;

static META: PluginMeta = PluginMeta {
    id: "experiments",
    name: "Experiments",
    description: "Marks your account as staff on this client only, unlocking the client's staff-gated experiment and developer tooling.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[],
    chat_commands: &[],
    settings: &[],
};

pub struct Experiments;

impl Plugin for Experiments {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn wants_dispatch(&self, name: &str) -> bool {
        routes::is_user_carrier(name)
    }

    fn on_dispatch(&mut self, _context: HookContext<'_>, event: &mut Dispatch) -> DispatchFlow {
        if let Some(user) = routes::user_object(event).and_then(Value::as_object_mut) {
            let flags = user.get("flags").and_then(Value::as_u64).unwrap_or(0);

            user.insert("flags".into(), Value::from(flags | STAFF_FLAG));
        }

        DispatchFlow::Forward
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use vibecord_plugin_api::Session;

    use super::*;
    use crate::testing::context;

    #[test]
    fn sets_staff_flag_on_ready_and_user_update() {
        let session = Session::default();
        let mut ready = Dispatch::new(
            "READY",
            Some(1),
            json!({ "user": { "id": "1", "flags": 64 } }),
        );
        let mut update = Dispatch::new("USER_UPDATE", Some(2), json!({ "id": "1" }));

        Experiments.on_dispatch(context(&session), &mut ready);
        Experiments.on_dispatch(context(&session), &mut update);

        assert_eq!(ready.data["user"]["flags"], json!(65));
        assert_eq!(update.data["flags"], json!(1));
    }
}
