use serde_json::{Value, json};
use vibecord_plugin_api::{
    FetchError, Fetched, PremiumType, RequestFlow, RestRequest, Session, SyntheticResponse,
};

const BAD_GATEWAY: u16 = 502;
const EPHEMERAL: u64 = 1 << 6;
const NOT_TEXT: &[&str] = &["attachments", "sticker_ids", "poll"];

pub const SHORT_LIMIT: usize = 2000;
const LONG_LIMIT: usize = 4000;

pub fn length_limit(session: &Session) -> usize {
    match session.premium {
        PremiumType::Nitro => LONG_LIMIT,
        _ => SHORT_LIMIT,
    }
}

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

pub fn unsure_whether_sent(fetched: &Fetched) -> Option<RequestFlow> {
    matches!(
        fetched.result,
        Err(FetchError::TimedOut { .. } | FetchError::Exchange { .. })
    )
    .then(|| {
        RequestFlow::Respond(SyntheticResponse::json(
            BAD_GATEWAY,
            json!({ "message": "vibecord could not tell whether this was sent" }),
        ))
    })
}

pub fn succeeded(fetched: &[Fetched], tag: &str) -> bool {
    Fetched::tagged(fetched, tag)
        .and_then(Fetched::success)
        .is_some()
}
