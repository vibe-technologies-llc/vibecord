use std::collections::BTreeMap;

use serde_json::{Map, Value, json};
use vibecord_plugin_api::{
    ChatCommand, ChatInvocation, ChatOption, ChatOptionKind, CommandReply, Dispatch, DispatchFlow,
    Effect, HookContext, Plugin, PluginMeta, RequestHead, RestResponse, Snowflake,
};

use crate::routes;

const EDIT_USER: &str = "edit-user";
const EDITED_USERS: &str = "edited-users";
const USER: &str = "user";
const NAME: &str = "name";
const SAVED_VERSION: u64 = 1;
const MAX_NAME_CHARS: usize = 32;
const MAX_EDITED: usize = 200;
const WATCHED: &[&str] = &[
    "READY",
    "READY_SUPPLEMENTAL",
    "GUILD_CREATE",
    "GUILD_MEMBER_ADD",
    "GUILD_MEMBER_UPDATE",
    "GUILD_MEMBERS_CHUNK",
    "MESSAGE_CREATE",
    "MESSAGE_UPDATE",
    "PRESENCE_UPDATE",
    "RELATIONSHIP_ADD",
    "RELATIONSHIP_UPDATE",
    "CHANNEL_CREATE",
    "CHANNEL_RECIPIENT_ADD",
    "TYPING_START",
    "VOICE_STATE_UPDATE",
    "THREAD_MEMBERS_UPDATE",
];

static META: PluginMeta = PluginMeta {
    id: "edit-users",
    name: "Edit Users",
    description: "Adds /edit-user, which shows someone under a name of your choice, only to you, and /edited-users to list them. Names already on screen change after a Discord restart.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[],
    chat_commands: &[
        ChatCommand {
            name: EDIT_USER,
            description: "Show someone under your own name for them, or clear it",
            options: &[
                ChatOption {
                    name: USER,
                    description: "Who to rename",
                    kind: ChatOptionKind::User,
                    required: true,
                },
                ChatOption {
                    name: NAME,
                    description: "The name to show; leave it out to show theirs again",
                    kind: ChatOptionKind::Text,
                    required: false,
                },
            ],
        },
        ChatCommand {
            name: EDITED_USERS,
            description: "List the people you renamed",
            options: &[],
        },
    ],
    settings: &[],
};

#[derive(Default)]
pub struct EditUsers {
    names: BTreeMap<Snowflake, String>,
    effects: Vec<Effect>,
}

fn is_member(object: &Map<String, Value>) -> bool {
    object.contains_key("roles") || object.contains_key("joined_at")
}

impl EditUsers {
    fn name_by_id(&self, id: Option<&Value>) -> Option<&String> {
        id.and_then(Snowflake::from_json)
            .and_then(|id| self.names.get(&id))
    }

    fn name_of(&self, user: Option<&Value>) -> Option<&String> {
        self.name_by_id(user.and_then(|user| user.get("id")))
    }

    fn rename(&self, value: &mut Value) {
        match value {
            Value::Object(object) => {
                let as_user = object
                    .contains_key("username")
                    .then(|| self.name_by_id(object.get("id")))
                    .flatten()
                    .cloned();
                let as_member = is_member(object)
                    .then(|| self.name_of(object.get("user")))
                    .flatten()
                    .cloned();
                let as_author = self.name_of(object.get("author")).cloned();

                if let Some(name) = as_user {
                    object.insert("global_name".into(), json!(name));
                }

                if let Some(name) = as_member {
                    object.insert("nick".into(), json!(name));
                }

                if let (Some(name), Some(Value::Object(member))) =
                    (as_author, object.get_mut("member"))
                {
                    member.insert("nick".into(), json!(name));
                }

                for nested in object.values_mut() {
                    self.rename(nested);
                }
            }

            Value::Array(items) => {
                for item in items {
                    self.rename(item);
                }
            }

            _ => {}
        }
    }

    fn save(&mut self) {
        self.effects.push(Effect::Save(json!({
            "version": SAVED_VERSION,
            "names": self.names.iter().map(|(id, name)| (id.to_string(), json!(name))).collect::<Map<_, _>>(),
        })));
    }

    fn edit(&mut self, invocation: &ChatInvocation<'_>) -> String {
        let Some(user) = invocation.user(USER) else {
            return "Pick someone to rename.".to_owned();
        };
        let name: String = invocation
            .text(NAME)
            .unwrap_or_default()
            .trim()
            .chars()
            .take(MAX_NAME_CHARS)
            .collect();

        let answer = if name.is_empty() {
            if self.names.remove(&user).is_none() {
                return format!("<@{user}> was not renamed.");
            }

            format!("<@{user}> shows under their own name again after a Discord restart.")
        } else {
            if !self.names.contains_key(&user) && self.names.len() >= MAX_EDITED {
                return format!("You renamed {MAX_EDITED} people already; clear one first.");
            }

            self.names.insert(user, name.clone());
            format!(
                "<@{user}> shows as **{name}** from now on; names already on screen change after a Discord restart."
            )
        };

        self.save();
        answer
    }

    fn list(&self) -> String {
        if self.names.is_empty() {
            return "You renamed nobody.".to_owned();
        }

        let lines: Vec<String> = self
            .names
            .iter()
            .map(|(id, name)| format!("`{id}` **{name}**"))
            .collect();

        format!("**Renamed people**\n{}", lines.join("\n"))
    }
}

impl Plugin for EditUsers {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn syncs_saved_state(&self) -> bool {
        true
    }

    fn restore(&mut self, saved: &Value) {
        if saved.get("version").and_then(Value::as_u64) != Some(SAVED_VERSION) {
            return;
        }

        self.names = saved
            .get("names")
            .and_then(Value::as_object)
            .into_iter()
            .flatten()
            .filter_map(|(id, name)| Some((id.parse().ok()?, name.as_str()?.to_owned())))
            .collect();
    }

    fn take_effects(&mut self) -> Vec<Effect> {
        std::mem::take(&mut self.effects)
    }

    fn wants_dispatch(&self, name: &str) -> bool {
        !self.names.is_empty() && WATCHED.contains(&name)
    }

    fn on_dispatch(&mut self, _context: HookContext<'_>, event: &mut Dispatch) -> DispatchFlow {
        self.rename(&mut event.data);

        DispatchFlow::Forward
    }

    fn wants_response(&self, head: &RequestHead) -> bool {
        !self.names.is_empty() && (routes::is_message_list(head) || routes::is_profile(head))
    }

    fn on_response(
        &mut self,
        _context: HookContext<'_>,
        _head: &RequestHead,
        response: &mut RestResponse,
    ) {
        if let Some(body) = response.body.as_mut() {
            self.rename(body);
        }
    }

    fn on_chat_command(
        &mut self,
        _context: HookContext<'_>,
        invocation: &ChatInvocation<'_>,
    ) -> CommandReply {
        CommandReply::text(match invocation.command {
            EDIT_USER => self.edit(invocation),
            _ => self.list(),
        })
    }
}

#[cfg(test)]
mod tests {
    use http::Method;
    use vibecord_plugin_api::Session;

    use super::*;
    use crate::testing::{context, head};

    fn command(plugin: &mut EditUsers, name: &str, options: &[(String, Value)]) -> String {
        let session = Session::default();

        plugin
            .on_chat_command(
                context(&session),
                &ChatInvocation {
                    command: name,
                    channel_id: Snowflake(1),
                    guild_id: None,
                    options,
                },
            )
            .content
    }

    fn renamed() -> EditUsers {
        let mut plugin = EditUsers::default();

        command(
            &mut plugin,
            EDIT_USER,
            &[(USER.into(), json!("7")), (NAME.into(), json!(" Mum "))],
        );
        plugin
    }

    #[test]
    fn renamed_people_show_under_the_chosen_name_everywhere() {
        let mut plugin = renamed();
        let session = Session::default();
        let mut message = Dispatch::new(
            "MESSAGE_CREATE",
            Some(1),
            json!({
                "author": { "id": "7", "username": "mother", "global_name": "M" },
                "member": { "nick": "Server Mum", "roles": [] },
                "mentions": [{ "id": "7", "username": "mother" }, { "id": "8", "username": "other" }],
                "content": "hi",
            }),
        );
        let mut chunk = Dispatch::new(
            "GUILD_MEMBERS_CHUNK",
            Some(2),
            json!({ "members": [{ "user": { "id": "7", "username": "mother" }, "roles": [], "nick": null }] }),
        );

        assert!(plugin.wants_dispatch("MESSAGE_CREATE"));

        plugin.on_dispatch(context(&session), &mut message);
        plugin.on_dispatch(context(&session), &mut chunk);

        assert_eq!(message.data["author"]["global_name"], json!("Mum"));
        assert_eq!(message.data["member"]["nick"], json!("Mum"));
        assert_eq!(message.data["mentions"][0]["global_name"], json!("Mum"));
        assert_eq!(message.data["mentions"][1].get("global_name"), None);
        assert_eq!(chunk.data["members"][0]["nick"], json!("Mum"));
        assert_eq!(
            chunk.data["members"][0]["user"]["global_name"],
            json!("Mum")
        );

        let mut page = RestResponse {
            status: 200,
            body: Some(json!([{ "author": { "id": "7", "username": "mother" } }])),
        };

        plugin.on_response(
            context(&session),
            &head(Method::GET, "/api/v9/channels/1/messages"),
            &mut page,
        );

        assert_eq!(page.body.unwrap()[0]["author"]["global_name"], json!("Mum"));
    }

    #[test]
    fn names_are_saved_listed_and_cleared() {
        let mut plugin = renamed();

        assert!(matches!(
            plugin.take_effects().as_slice(),
            [Effect::Save(saved)] if saved["names"]["7"] == json!("Mum")
        ));
        assert_eq!(
            command(&mut plugin, EDITED_USERS, &[]),
            "**Renamed people**\n`7` **Mum**"
        );

        let mut restored = EditUsers::default();

        restored.restore(&json!({ "version": 1, "names": { "7": "Mum" } }));

        assert!(restored.wants_dispatch("READY"));
        assert!(
            command(&mut restored, EDIT_USER, &[(USER.into(), json!("7"))])
                .contains("own name again")
        );
        assert!(!restored.wants_dispatch("READY"));
        assert_eq!(
            command(&mut restored, EDITED_USERS, &[]),
            "You renamed nobody."
        );
    }
}
