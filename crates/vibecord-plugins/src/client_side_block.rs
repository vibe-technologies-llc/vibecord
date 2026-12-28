use std::collections::HashSet;

use serde_json::{Value, json};
use vibecord_plugin_api::{
    Dispatch, DispatchFlow, HookContext, Plugin, PluginMeta, PluginSettings, RequestHead,
    RestResponse, SettingSpec, Snowflake,
};

use crate::{carriers, routes, terms};

const USERS: &str = "users";
const HIDDEN_NAME: &str = "Hidden user";
const OFFLINE: &str = "offline";
const DRAWN_FIELDS: &[&str] = &["avatar", "avatar_decoration_data", "collectibles", "banner"];
const WATCHED: &[&str] = &[
    "READY",
    "READY_SUPPLEMENTAL",
    "GUILD_CREATE",
    "GUILD_MEMBER_LIST_UPDATE",
    "CALL_CREATE",
    "VOICE_STATE_UPDATE",
    "PRESENCE_UPDATE",
    "TYPING_START",
    "MESSAGE_CREATE",
    "MESSAGE_UPDATE",
];

static META: PluginMeta = PluginMeta {
    id: "client-side-block",
    name: "Client-side Block",
    description: "Hides chosen people: messages, typing, voice and member list. Loaded history keeps their messages as empty ones, so a short page is not taken for the start of the channel.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[],
    chat_commands: &[],
    settings: &[SettingSpec::text(
        USERS,
        "Ids of the people to hide, separated by commas.",
        "",
    )],
};

#[derive(Default)]
pub struct ClientSideBlock {
    users: HashSet<Snowflake>,
}

fn replace_present(object: &mut Value, key: &str, value: Value) {
    if let Some(slot) = object.get_mut(key) {
        *slot = value;
    }
}

fn neutralise(person: &mut Value) {
    if let Some(user) = person.get_mut("user") {
        replace_present(user, "username", json!(HIDDEN_NAME));
        replace_present(user, "global_name", json!(HIDDEN_NAME));

        for field in DRAWN_FIELDS {
            replace_present(user, field, Value::Null);
        }
    }

    replace_present(person, "nick", json!(HIDDEN_NAME));

    for field in DRAWN_FIELDS {
        replace_present(person, field, Value::Null);
    }

    if let Some(presence) = person.get_mut("presence") {
        take_offline(presence);
    }
}

fn take_offline(presence: &mut Value) {
    replace_present(presence, "status", json!(OFFLINE));
    replace_present(presence, "activities", json!([]));
    replace_present(presence, "client_status", json!({}));
}

fn member_of(state: &Value) -> Option<Snowflake> {
    Snowflake::field(state, "user_id").or_else(|| {
        state
            .get("member")?
            .get("user")
            .and_then(|user| Snowflake::field(user, "id"))
    })
}

impl ClientSideBlock {
    fn is_hidden(&self, context: HookContext<'_>, user: Option<Snowflake>) -> bool {
        user.is_some_and(|user| self.users.contains(&user) && !context.session.is_self(user))
    }

    fn drop_reference(&self, context: HookContext<'_>, message: &mut Value) {
        if let Some(referenced) = message.get_mut("referenced_message")
            && self.is_hidden(context, carriers::author_of(referenced))
        {
            *referenced = Value::Null;
        }
    }

    fn filter_voice_states(&self, context: HookContext<'_>, object: &mut Value) {
        if let Some(states) = object.get_mut("voice_states").and_then(Value::as_array_mut) {
            states.retain(|state| !self.is_hidden(context, member_of(state)));
        }
    }

    fn filter_guild_voice(&self, context: HookContext<'_>, data: &mut Value) {
        for guild in data
            .get_mut("guilds")
            .and_then(Value::as_array_mut)
            .into_iter()
            .flatten()
        {
            self.filter_voice_states(context, guild);
        }
    }

    fn hide_member_rows(&self, context: HookContext<'_>, data: &mut Value) {
        for op in data
            .get_mut("ops")
            .and_then(Value::as_array_mut)
            .into_iter()
            .flatten()
        {
            let Some(op) = op.as_object_mut() else {
                continue;
            };

            for (key, value) in op {
                match (key.as_str(), value) {
                    ("items", Value::Array(items)) => {
                        for item in items {
                            self.hide_member_row(context, item);
                        }
                    }

                    ("item", item) => self.hide_member_row(context, item),

                    _ => {}
                }
            }
        }
    }

    fn hide_member_row(&self, context: HookContext<'_>, item: &mut Value) {
        let Some(member) = item.get_mut("member") else {
            return;
        };
        let user = member
            .get("user")
            .and_then(|user| Snowflake::field(user, "id"));

        if self.is_hidden(context, user) {
            neutralise(member);
        }
    }
}

impl Plugin for ClientSideBlock {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn configure(&mut self, settings: &PluginSettings) {
        self.users = terms::ids(settings.text(USERS));
    }

    fn wants_dispatch(&self, name: &str) -> bool {
        !self.users.is_empty() && WATCHED.contains(&name)
    }

    fn on_dispatch(&mut self, context: HookContext<'_>, event: &mut Dispatch) -> DispatchFlow {
        let data = &mut event.data;

        match event.name.as_str() {
            "MESSAGE_CREATE" | "MESSAGE_UPDATE" => {
                if self.is_hidden(context, carriers::author_of(data)) {
                    return DispatchFlow::Drop;
                }

                self.drop_reference(context, data);
            }

            "TYPING_START" => {
                if self.is_hidden(context, Snowflake::field(data, "user_id")) {
                    return DispatchFlow::Drop;
                }
            }

            "VOICE_STATE_UPDATE" => {
                if self.is_hidden(context, member_of(data)) {
                    replace_present(data, "channel_id", Value::Null);
                }
            }

            "PRESENCE_UPDATE" => {
                let user = data
                    .get("user")
                    .and_then(|user| Snowflake::field(user, "id"));

                if self.is_hidden(context, user) {
                    take_offline(data);
                }
            }

            "GUILD_MEMBER_LIST_UPDATE" => self.hide_member_rows(context, data),
            "READY" | "READY_SUPPLEMENTAL" => self.filter_guild_voice(context, data),

            _ => self.filter_voice_states(context, data),
        }

        DispatchFlow::Forward
    }

    fn wants_response(&self, head: &RequestHead) -> bool {
        !self.users.is_empty() && routes::is_message_list(head)
    }

    fn on_response(
        &mut self,
        context: HookContext<'_>,
        _head: &RequestHead,
        response: &mut RestResponse,
    ) {
        for message in carriers::page_messages(response) {
            if self.is_hidden(context, carriers::author_of(message)) {
                carriers::blank(message);
            }

            self.drop_reference(context, message);
        }
    }
}

#[cfg(test)]
mod tests {
    use http::Method;
    use vibecord_plugin_api::Session;

    use super::*;
    use crate::testing::{configured, context, head};

    fn plugin() -> ClientSideBlock {
        configured(ClientSideBlock::default(), json!({ "users": "7" }))
    }

    fn run(plugin: &mut ClientSideBlock, name: &str, data: Value) -> (DispatchFlow, Value) {
        let session = Session::default();
        let mut event = Dispatch::new(name, Some(1), data);

        let flow = plugin.on_dispatch(context(&session), &mut event);

        (flow, event.data)
    }

    fn twice(plugin: &mut ClientSideBlock, name: &str, data: Value) -> Value {
        let (_, once) = run(plugin, name, data);
        let (_, again) = run(plugin, name, once.clone());

        assert_eq!(once, again);

        once
    }

    #[test]
    fn their_messages_typing_and_replies_disappear() {
        let mut plugin = plugin();
        let message = json!({ "author": { "id": "7" } });
        let reply = json!({ "author": { "id": "8" }, "referenced_message": message });

        assert_eq!(
            run(&mut plugin, "MESSAGE_CREATE", message.clone()).0,
            DispatchFlow::Drop
        );
        assert_eq!(
            run(&mut plugin, "TYPING_START", json!({ "user_id": "7" })).0,
            DispatchFlow::Drop
        );
        assert_eq!(
            run(&mut plugin, "TYPING_START", json!({ "user_id": "8" })).0,
            DispatchFlow::Forward
        );
        assert_eq!(
            twice(&mut plugin, "MESSAGE_CREATE", reply)["referenced_message"],
            Value::Null
        );
    }

    #[test]
    fn member_rows_stay_in_place_but_lose_what_is_drawn() {
        let mut plugin = plugin();
        let member = |id: &str| {
            json!({ "member": {
                "user": { "id": id, "username": "n", "avatar": "a" },
                "nick": "nick",
                "presence": { "status": "online", "activities": [{}] },
            } })
        };
        let update = json!({ "ops": [
            { "op": "SYNC", "items": [{ "group": { "id": "online" } }, member("7"), member("8")] },
            { "op": "UPDATE", "item": member("7") },
            { "op": "DELETE", "index": 2 },
        ] });

        let data = twice(&mut plugin, "GUILD_MEMBER_LIST_UPDATE", update);

        let items = data["ops"][0]["items"].as_array().unwrap();
        let hidden = &items[1]["member"];

        assert_eq!(items.len(), 3);
        assert_eq!(hidden["user"]["username"], HIDDEN_NAME);
        assert_eq!(hidden["user"]["avatar"], Value::Null);
        assert_eq!(hidden["nick"], HIDDEN_NAME);
        assert_eq!(hidden["presence"]["status"], OFFLINE);
        assert_eq!(items[2], member("8"));
        assert_eq!(data["ops"][1]["item"]["member"]["nick"], HIDDEN_NAME);
    }

    #[test]
    fn voice_states_leave_every_carrier() {
        let mut plugin = plugin();
        let states = json!([{ "user_id": "7" }, { "user_id": "8" }]);

        let ready = twice(
            &mut plugin,
            "READY",
            json!({ "guilds": [{ "voice_states": states }] }),
        );
        let created = twice(
            &mut plugin,
            "GUILD_CREATE",
            json!({ "voice_states": states }),
        );
        let update = twice(
            &mut plugin,
            "VOICE_STATE_UPDATE",
            json!({ "user_id": "7", "channel_id": "3" }),
        );

        assert_eq!(
            ready["guilds"][0]["voice_states"],
            json!([{ "user_id": "8" }])
        );
        assert_eq!(created["voice_states"], json!([{ "user_id": "8" }]));
        assert_eq!(update["channel_id"], Value::Null);
    }

    #[test]
    fn pages_keep_their_length_and_malformed_items_pass() {
        let mut plugin = plugin();
        let session = Session::default();
        let page = head(Method::GET, "/api/v9/channels/5/messages");
        let mut response = RestResponse {
            status: 200,
            body: Some(json!([
                { "author": { "id": "7" }, "content": "x", "sticker_items": [{}] },
                { "author": { "id": "8" }, "content": "y" },
            ])),
        };

        plugin.on_response(context(&session), &page, &mut response);

        let first = response.body.clone();

        plugin.on_response(context(&session), &page, &mut response);

        let odd = twice(
            &mut plugin,
            "GUILD_MEMBER_LIST_UPDATE",
            json!({ "ops": [5] }),
        );

        assert_eq!(response.body, first);
        assert_eq!(first.as_ref().unwrap()[0]["content"], "");
        assert_eq!(first.as_ref().unwrap()[0]["sticker_items"], json!([]));
        assert_eq!(first.as_ref().unwrap()[1]["content"], "y");
        assert_eq!(odd, json!({ "ops": [5] }));
        assert!(!ClientSideBlock::default().wants_dispatch("READY"));
    }
}
