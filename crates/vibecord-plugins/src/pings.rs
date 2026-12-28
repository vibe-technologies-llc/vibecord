use serde_json::Value;
use vibecord_plugin_api::Snowflake;

pub fn mentions_user(message: &Value, user: Snowflake) -> bool {
    message
        .get("mentions")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .any(|mentioned| Snowflake::field(mentioned, "id") == Some(user))
}

pub fn mentions_everyone(message: &Value) -> bool {
    message.get("mention_everyone").and_then(Value::as_bool) == Some(true)
}

pub fn mentions_role(message: &Value, roles: &[Snowflake]) -> bool {
    message
        .get("mention_roles")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Snowflake::from_json)
        .any(|role| roles.contains(&role))
}
