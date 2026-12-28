use serde_json::{Value, json};
use vibecord_plugin_api::{Dispatch, MessageInvocation};

const MARK: &str = "vibecord_local_hide";

pub fn deletion(invocation: &MessageInvocation<'_>) -> Dispatch {
    let mut data = json!({
        "id": invocation.message_id.json(),
        "channel_id": invocation.channel_id.json(),
        MARK: true,
    });

    if let Some(guild) = invocation.guild_id {
        data["guild_id"] = guild.json();
    }

    Dispatch::new("MESSAGE_DELETE", None, data)
}

pub fn is_local(data: &Value) -> bool {
    data.get(MARK).and_then(Value::as_bool) == Some(true)
}
