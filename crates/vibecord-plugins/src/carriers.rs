use serde_json::{Map, Value, json};
use vibecord_plugin_api::{HookContext, RequestHead, RestResponse, Snowflake};

use crate::routes;

pub const USER_EVENTS: &[&str] = &[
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

const EMPTIED_LISTS: &[&str] = &[
    "embeds",
    "attachments",
    "sticker_items",
    "stickers",
    "components",
    "message_snapshots",
];

pub fn is_message_event(name: &str) -> bool {
    matches!(name, "MESSAGE_CREATE" | "MESSAGE_UPDATE")
}

pub fn page_messages(response: &mut RestResponse) -> impl Iterator<Item = &mut Value> {
    response
        .body
        .as_mut()
        .and_then(Value::as_array_mut)
        .into_iter()
        .flatten()
}

pub fn author_of(message: &Value) -> Option<Snowflake> {
    message
        .get("author")
        .and_then(|author| Snowflake::field(author, "id"))
}

pub fn each_body(message: &mut Value, visit: &mut impl FnMut(&mut Value)) {
    visit(message);

    if let Some(referenced) = message
        .get_mut("referenced_message")
        .filter(|referenced| referenced.is_object())
    {
        visit(referenced);
    }

    for snapshot in message
        .get_mut("message_snapshots")
        .and_then(Value::as_array_mut)
        .into_iter()
        .flatten()
    {
        if let Some(inner) = snapshot.get_mut("message") {
            visit(inner);
        }
    }
}

pub fn blank(message: &mut Value) {
    let Some(message) = message.as_object_mut() else {
        return;
    };

    message.insert("content".to_owned(), json!(""));

    for field in EMPTIED_LISTS {
        if message.contains_key(*field) {
            message.insert((*field).to_owned(), json!([]));
        }
    }

    if message.contains_key("poll") {
        message.insert("poll".to_owned(), Value::Null);
    }
}

pub fn is_own_profile(context: HookContext<'_>, head: &RequestHead, body: &Value) -> bool {
    let route_user = routes::profile_user(head);
    let body_user = body
        .get("user")
        .and_then(|user| Snowflake::field(user, "id"));

    route_user.is_none()
        || [route_user, body_user]
            .into_iter()
            .flatten()
            .any(|id| context.session.is_self(id))
}

pub fn is_member(object: &Map<String, Value>) -> bool {
    object.contains_key("roles") || object.contains_key("joined_at")
}

fn id_of(value: Option<&Value>) -> Option<Snowflake> {
    value.and_then(Snowflake::from_json)
}

fn owner_of(
    object: &Map<String, Value>,
    key: &str,
    inherited: Option<Snowflake>,
) -> Option<Snowflake> {
    let is_user = object.contains_key("username")
        || object.contains_key("discriminator")
        || matches!(key, "user" | "author");

    id_of(object.get("user_id"))
        .or_else(|| id_of(object.get("user")?.get("id")))
        .or_else(|| is_user.then(|| id_of(object.get("id"))).flatten())
        .or_else(|| {
            matches!(key, "member" | "user_profile" | "guild_member_profile")
                .then_some(inherited)
                .flatten()
        })
}

pub fn each_object(
    value: &mut Value,
    visit: &mut impl FnMut(&mut Map<String, Value>, Option<Snowflake>),
) {
    walk(value, "", None, visit);
}

fn walk(
    value: &mut Value,
    key: &str,
    inherited: Option<Snowflake>,
    visit: &mut impl FnMut(&mut Map<String, Value>, Option<Snowflake>),
) {
    match value {
        Value::Object(object) => {
            let owner = owner_of(object, key, inherited);
            let member_owner =
                id_of(object.get("author").and_then(|author| author.get("id"))).or(owner);

            visit(object, owner);

            for (key, nested) in object.iter_mut() {
                let passed = if key == "member" { member_owner } else { owner };

                walk(nested, key, passed, visit);
            }
        }

        Value::Array(items) => {
            for item in items {
                walk(item, key, inherited, visit);
            }
        }

        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn owners_follow_users_members_and_authors() {
        let mut value = json!({
            "author": { "id": "1", "username": "a" },
            "member": { "roles": [] },
            "mentions": [{ "id": "2", "username": "b", "member": { "roles": [] } }],
        });
        let mut owners = Vec::new();

        each_object(&mut value, &mut |object, owner| {
            if object.contains_key("roles") {
                owners.push(owner);
            }
        });

        assert_eq!(owners, [Some(Snowflake(1)), Some(Snowflake(2))]);
    }
}
