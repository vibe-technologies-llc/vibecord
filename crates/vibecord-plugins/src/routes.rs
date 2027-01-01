use http::Method;
use serde_json::Value;
use vibecord_plugin_api::{Dispatch, RequestHead, Snowflake};

const TELEMETRY_ROUTES: &[&str] = &["science", "metrics", "track"];

pub fn is_telemetry(head: &RequestHead) -> bool {
    head.route_segments()
        .and_then(|segments| segments.first().copied())
        .is_some_and(|first| TELEMETRY_ROUTES.contains(&first))
}

pub fn is_message_send(head: &RequestHead) -> bool {
    head.matches(&Method::POST, &["channels", "*", "messages"])
}

pub fn is_invite_create(head: &RequestHead) -> bool {
    head.matches(&Method::POST, &["channels", "*", "invites"])
}

pub fn is_message_list(head: &RequestHead) -> bool {
    head.matches(&Method::GET, &["channels", "*", "messages"])
}

pub fn is_attachment_upload(head: &RequestHead) -> bool {
    head.matches(&Method::POST, &["channels", "*", "attachments"])
}

pub fn is_message_delete(head: &RequestHead) -> bool {
    head.matches(&Method::DELETE, &["channels", "*", "messages", "*"])
}

pub fn message_of(head: &RequestHead) -> Option<Snowflake> {
    head.route_segments()?.get(3)?.parse().ok()
}

pub fn is_message_edit(head: &RequestHead) -> bool {
    head.matches(&Method::PATCH, &["channels", "*", "messages", "*"])
}

pub fn is_profile(head: &RequestHead) -> bool {
    head.matches(&Method::GET, &["users", "*", "profile"])
}

pub fn profile_user(head: &RequestHead) -> Option<Snowflake> {
    head.route_segments()?.get(1)?.parse().ok()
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
