use serde_json::Value;
use vibecord_plugin_api::{Fetched, RestRequest};

const EPHEMERAL: u64 = 1 << 6;
const NOT_TEXT: &[&str] = &["attachments", "sticker_ids", "poll"];

pub fn text_only(request: &RestRequest) -> Option<&str> {
    let body = request.body.as_ref()?;

    let carries_more = NOT_TEXT.iter().any(|key| {
        body.get(key)
            .and_then(Value::as_array)
            .map_or_else(|| body.get(key).is_some(), |items| !items.is_empty())
    });

    if carries_more {
        return None;
    }

    body.get("content").and_then(Value::as_str)
}

pub fn is_ephemeral(message: &Value) -> bool {
    message
        .get("flags")
        .and_then(Value::as_u64)
        .is_some_and(|flags| flags & EPHEMERAL != 0)
}

pub fn succeeded(fetched: &[Fetched], tag: &str) -> bool {
    Fetched::tagged(fetched, tag)
        .and_then(Fetched::success)
        .is_some()
}
