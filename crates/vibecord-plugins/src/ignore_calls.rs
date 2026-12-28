use std::collections::{HashMap, HashSet};

use serde_json::Value;
use vibecord_plugin_api::{
    Dispatch, DispatchFlow, HookContext, Plugin, PluginMeta, PluginSettings, SettingSpec, Snowflake,
};

use crate::{bounded::Bounded, terms};

const USERS: &str = "users";
const GROUPS: &str = "groups";
const DIRECT_MESSAGE: u64 = 1;
const MAX_CALLS: usize = 100;

static META: PluginMeta = PluginMeta {
    id: "ignore-calls",
    name: "Ignore Calls",
    description: "Stops calls from chosen people and group chats from ringing you. You can still join them.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[],
    chat_commands: &[],
    settings: &[
        SettingSpec::text(
            USERS,
            "Ids of people whose calls do not ring, separated by commas.",
            "",
        ),
        SettingSpec::text(
            GROUPS,
            "Ids of group chats whose calls do not ring, separated by commas.",
            "",
        ),
    ],
};

pub struct IgnoreCalls {
    users: HashSet<Snowflake>,
    groups: HashSet<Snowflake>,
    direct: HashMap<Snowflake, Snowflake>,
    ignored: Bounded<Snowflake, ()>,
}

impl Default for IgnoreCalls {
    fn default() -> Self {
        Self {
            users: HashSet::new(),
            groups: HashSet::new(),
            direct: HashMap::new(),
            ignored: Bounded::new(MAX_CALLS),
        }
    }
}

fn items<'a>(object: &'a Value, key: &str) -> impl Iterator<Item = &'a Value> {
    object
        .get(key)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
}

impl IgnoreCalls {
    fn learn_channel(&mut self, channel: &Value) {
        if channel.get("type").and_then(Value::as_u64) != Some(DIRECT_MESSAGE) {
            return;
        }

        let recipient = items(channel, "recipient_ids")
            .find_map(Snowflake::from_json)
            .or_else(|| items(channel, "recipients").find_map(|user| Snowflake::field(user, "id")));

        if let Some((id, recipient)) = Snowflake::field(channel, "id").zip(recipient) {
            self.direct.insert(id, recipient);
        }
    }

    fn is_listed(&self, context: HookContext<'_>, channel: Snowflake, call: &Value) -> bool {
        let caller_listed = items(call, "voice_states")
            .filter_map(|state| Snowflake::field(state, "user_id"))
            .any(|user| self.users.contains(&user) && !context.session.is_self(user));

        self.groups.contains(&channel)
            || self
                .direct
                .get(&channel)
                .is_some_and(|recipient| self.users.contains(recipient))
            || caller_listed
    }

    fn on_call(&mut self, context: HookContext<'_>, call: &mut Value) {
        let Some(channel) = Snowflake::field(call, "channel_id") else {
            return;
        };

        if self.is_listed(context, channel, call) {
            self.ignored.insert(channel, ());
        }

        if !self.ignored.contains(&channel) {
            return;
        }

        if let Some(ringing) = call.get_mut("ringing").and_then(Value::as_array_mut) {
            ringing.retain(|user| {
                !Snowflake::from_json(user).is_some_and(|user| context.session.is_self(user))
            });
        }
    }
}

impl Plugin for IgnoreCalls {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn configure(&mut self, settings: &PluginSettings) {
        let users = terms::ids(settings.text(USERS));
        let groups = terms::ids(settings.text(GROUPS));

        if users != self.users || groups != self.groups {
            self.ignored.clear();
        }

        self.users = users;
        self.groups = groups;
    }

    fn wants_dispatch(&self, name: &str) -> bool {
        matches!(
            name,
            "READY" | "CHANNEL_CREATE" | "CALL_CREATE" | "CALL_UPDATE" | "CALL_DELETE"
        )
    }

    fn on_dispatch(&mut self, context: HookContext<'_>, event: &mut Dispatch) -> DispatchFlow {
        match event.name.as_str() {
            "READY" => {
                for channel in items(&event.data, "private_channels") {
                    self.learn_channel(channel);
                }
            }

            "CHANNEL_CREATE" => self.learn_channel(&event.data),

            "CALL_DELETE" => {
                if let Some(channel) = Snowflake::field(&event.data, "channel_id") {
                    self.ignored.remove(&channel);
                }
            }

            _ => self.on_call(context, &mut event.data),
        }

        DispatchFlow::Forward
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use vibecord_plugin_api::Session;

    use super::*;
    use crate::testing::{configured, context};

    fn run(plugin: &mut IgnoreCalls, name: &str, data: Value) -> Value {
        let session = Session {
            user_id: Some(Snowflake(1)),
            ..Session::default()
        };
        let mut event = Dispatch::new(name, Some(1), data);

        plugin.on_dispatch(context(&session), &mut event);

        event.data
    }

    fn plugin() -> IgnoreCalls {
        configured(
            IgnoreCalls::default(),
            json!({ "users": "7", "groups": "30" }),
        )
    }

    fn call(channel: &str, caller: &str) -> Value {
        json!({
            "channel_id": channel,
            "ringing": ["1", "9"],
            "voice_states": [{ "user_id": caller }],
        })
    }

    #[test]
    fn listed_callers_and_groups_do_not_ring() {
        let mut plugin = plugin();

        run(
            &mut plugin,
            "READY",
            json!({ "private_channels": [{ "id": "20", "type": 1, "recipient_ids": ["7"] }] }),
        );

        let by_voice = run(&mut plugin, "CALL_CREATE", call("10", "7"));
        let by_channel = run(&mut plugin, "CALL_CREATE", call("20", "1"));
        let group = run(&mut plugin, "CALL_CREATE", call("30", "8"));
        let other = run(&mut plugin, "CALL_CREATE", call("40", "8"));
        let update = run(
            &mut plugin,
            "CALL_UPDATE",
            json!({ "channel_id": "10", "ringing": ["1"] }),
        );

        assert_eq!(by_voice["ringing"], json!(["9"]));
        assert_eq!(by_channel["ringing"], json!(["9"]));
        assert_eq!(group["ringing"], json!(["9"]));
        assert_eq!(other, call("40", "8"));
        assert_eq!(update["ringing"], json!([]));
        assert_eq!(run(&mut plugin, "CALL_CREATE", by_voice.clone()), by_voice);
    }

    #[test]
    fn an_ended_call_is_forgotten_and_odd_shapes_pass() {
        let mut plugin = plugin();

        run(&mut plugin, "CALL_CREATE", call("10", "7"));
        run(&mut plugin, "CALL_DELETE", json!({ "channel_id": "10" }));

        let later = json!({ "channel_id": "10", "ringing": ["1"] });

        assert_eq!(run(&mut plugin, "CALL_UPDATE", later.clone()), later);
        assert_eq!(
            run(&mut plugin, "CALL_CREATE", json!({ "ringing": 3 })),
            json!({ "ringing": 3 })
        );
    }
}
