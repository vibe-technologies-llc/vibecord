use http::Method;
use serde_json::Value;
use vibecord_plugin_api::{Dispatch, RequestHead, Snowflake};

pub fn is_message_send(head: &RequestHead) -> bool {
    head.matches(&Method::POST, &["channels", "*", "messages"])
}

pub fn is_message_edit(head: &RequestHead) -> bool {
    head.matches(&Method::PATCH, &["channels", "*", "messages", "*"])
}

pub fn channel_of(head: &RequestHead) -> Option<Snowflake> {
    head.route_segments()?.get(1)?.parse().ok()
}

pub fn user_object(event: &mut Dispatch) -> Option<&mut Value> {
    match event.name.as_str() {
        "READY" => event.data.get_mut("user"),
        "USER_UPDATE" => Some(&mut event.data),
        _ => None,
    }
}

pub fn is_user_carrier(name: &str) -> bool {
    matches!(name, "READY" | "USER_UPDATE")
}
