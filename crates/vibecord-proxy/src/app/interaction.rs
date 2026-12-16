use serde_json::Value;
use vibecord_plugin_api::Snowflake;

const APPLICATION_COMMAND: u64 = 2;
const MESSAGE_COMPONENT: u64 = 3;
const MODAL_SUBMIT: u64 = 5;
const CHAT_INPUT: u64 = 1;
const MESSAGE_TARGET: u64 = 3;
const PAYLOAD_FIELD: &str = "payload_json";

#[derive(Clone, Debug, PartialEq)]
pub struct Origin {
    pub channel_id: Snowflake,
    pub guild_id: Option<Snowflake>,
    pub nonce: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Interaction {
    ChatCommand {
        origin: Origin,
        name: String,
        options: Vec<(String, Value)>,
    },
    MessageCommand {
        origin: Origin,
        name: String,
        target: Snowflake,
    },
    Component {
        origin: Origin,
        message_id: Snowflake,
        custom_id: String,
        values: Vec<String>,
    },
    ModalSubmit {
        origin: Origin,
        custom_id: String,
        fields: Vec<(String, String)>,
    },
}

impl Interaction {
    pub fn origin(&self) -> &Origin {
        match self {
            Self::ChatCommand { origin, .. }
            | Self::MessageCommand { origin, .. }
            | Self::Component { origin, .. }
            | Self::ModalSubmit { origin, .. } => origin,
        }
    }

    pub fn parse_for(application: Snowflake, content_type: &str, body: &[u8]) -> Option<Self> {
        let payload = payload(content_type, body)?;

        if Snowflake::field(&payload, "application_id") != Some(application) {
            return None;
        }

        let origin = Origin {
            channel_id: Snowflake::field(&payload, "channel_id")?,
            guild_id: Snowflake::field(&payload, "guild_id"),
            nonce: payload
                .get("nonce")
                .and_then(Value::as_str)
                .map(str::to_owned),
        };
        let data = payload.get("data")?;
        let text = |key: &str| data.get(key).and_then(Value::as_str).map(str::to_owned);

        match payload.get("type").and_then(Value::as_u64)? {
            APPLICATION_COMMAND => match data.get("type").and_then(Value::as_u64)? {
                CHAT_INPUT => Some(Self::ChatCommand {
                    origin,
                    name: text("name")?,
                    options: options(data),
                }),
                MESSAGE_TARGET => Some(Self::MessageCommand {
                    origin,
                    name: text("name")?,
                    target: Snowflake::field(data, "target_id")?,
                }),
                _ => None,
            },
            MESSAGE_COMPONENT => Some(Self::Component {
                message_id: Snowflake::field(&payload, "message_id")?,
                custom_id: text("custom_id")?,
                values: data
                    .get("values")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect(),
                origin,
            }),

            MODAL_SUBMIT => {
                let mut fields = Vec::new();

                collect_fields(data.get("components"), &mut fields);

                Some(Self::ModalSubmit {
                    origin,
                    custom_id: text("custom_id")?,
                    fields,
                })
            }

            _ => None,
        }
    }
}

fn options(data: &Value) -> Vec<(String, Value)> {
    data.get("options")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|option| {
            Some((
                option.get("name")?.as_str()?.to_owned(),
                option.get("value")?.clone(),
            ))
        })
        .collect()
}

fn collect_fields(components: Option<&Value>, fields: &mut Vec<(String, String)>) {
    let Some(components) = components else {
        return;
    };

    match components {
        Value::Array(items) => {
            for item in items {
                collect_fields(Some(item), fields);
            }
        }

        Value::Object(object) => {
            if let (Some(Value::String(id)), Some(Value::String(value))) =
                (object.get("custom_id"), object.get("value"))
            {
                fields.push((id.clone(), value.clone()));
            }

            collect_fields(object.get("components"), fields);
            collect_fields(object.get("component"), fields);
        }

        _ => {}
    }
}

fn payload(content_type: &str, body: &[u8]) -> Option<Value> {
    let lowered = content_type.trim_start().to_ascii_lowercase();

    if lowered.starts_with("application/json") {
        return serde_json::from_slice(body).ok();
    }

    if lowered.starts_with("multipart/form-data") {
        let boundary = boundary(content_type)?;
        let part = multipart_field(body, boundary.as_bytes(), PAYLOAD_FIELD)?;

        return serde_json::from_slice(part).ok();
    }

    None
}

fn boundary(content_type: &str) -> Option<String> {
    content_type.split(';').skip(1).find_map(|parameter| {
        let (name, value) = parameter.split_once('=')?;

        name.trim()
            .eq_ignore_ascii_case("boundary")
            .then(|| value.trim().trim_matches('"').to_owned())
    })
}

fn multipart_field<'a>(body: &'a [u8], boundary: &[u8], field: &str) -> Option<&'a [u8]> {
    let delimiter = [b"--".as_slice(), boundary].concat();
    let wanted = format!("name=\"{field}\"");

    let mut rest = body;

    while let Some(start) = find(rest, &delimiter) {
        rest = &rest[start + delimiter.len()..];

        let headers_end = find(rest, b"\r\n\r\n")?;
        let headers = String::from_utf8_lossy(&rest[..headers_end]);
        let content = &rest[headers_end + 4..];
        let content_end = find(content, &delimiter)?;

        let value = content[..content_end]
            .strip_suffix(b"\r\n")
            .unwrap_or(&content[..content_end]);

        if headers.lines().any(|line| {
            line.to_ascii_lowercase().starts_with("content-disposition") && line.contains(&wanted)
        }) {
            return Some(value);
        }

        rest = &content[content_end..];
    }

    None
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    const APP: Snowflake = Snowflake(77);

    fn parse(body: Value) -> Option<Interaction> {
        Interaction::parse_for(APP, "application/json", body.to_string().as_bytes())
    }

    #[test]
    fn slash_command_with_options() {
        let interaction = parse(json!({
            "type": 2, "application_id": "77", "channel_id": "5", "guild_id": "6", "nonce": "n1",
            "data": { "type": 1, "name": "vibecord", "options": [{ "type": 3, "name": "plugin", "value": "message-logger" }] }
        }));

        assert_eq!(
            interaction,
            Some(Interaction::ChatCommand {
                origin: Origin {
                    channel_id: Snowflake(5),
                    guild_id: Some(Snowflake(6)),
                    nonce: Some("n1".into()),
                },
                name: "vibecord".into(),
                options: vec![("plugin".into(), json!("message-logger"))],
            })
        );
    }

    #[test]
    fn other_applications_are_not_recognised() {
        assert_eq!(
            parse(
                json!({ "type": 2, "application_id": "78", "channel_id": "5", "data": { "type": 1, "name": "x" } })
            ),
            None
        );
        assert_eq!(Interaction::parse_for(APP, "text/plain", b"{}"), None);
    }

    #[test]
    fn message_commands_components_and_modals() {
        assert!(matches!(
            parse(
                json!({ "type": 2, "application_id": "77", "channel_id": "5",
                "data": { "type": 3, "name": "View Raw", "target_id": "99" } })
            ),
            Some(Interaction::MessageCommand {
                target: Snowflake(99),
                ..
            })
        ));

        assert!(matches!(
            parse(json!({ "type": 3, "application_id": "77", "channel_id": "5", "message_id": "12",
                "data": { "component_type": 3, "custom_id": "vibecord:open", "values": ["no-track"] } })),
            Some(Interaction::Component { message_id: Snowflake(12), ref values, .. }) if values == &["no-track"]
        ));

        let Some(Interaction::ModalSubmit { fields, .. }) = parse(json!({
            "type": 5, "application_id": "77", "channel_id": "5",
            "data": { "custom_id": "vibecord:save:x:1", "components": [
                { "type": 1, "components": [{ "type": 4, "custom_id": "a", "value": "1" }] },
                { "type": 18, "component": { "type": 4, "custom_id": "b", "value": "two" } }
            ] }
        })) else {
            panic!("expected a modal submission");
        };

        assert_eq!(
            fields,
            vec![("a".into(), "1".into()), ("b".into(), "two".into())]
        );
    }

    #[test]
    fn multipart_payload_json_is_read() {
        let body = concat!(
            "--XyZ\r\n",
            "Content-Disposition: form-data; name=\"files[0]\"; filename=\"a.txt\"\r\n\r\n",
            "hello\r\n",
            "--XyZ\r\n",
            "Content-Disposition: form-data; name=\"payload_json\"\r\n",
            "Content-Type: application/json\r\n\r\n",
            "{\"type\":2,\"application_id\":\"77\",\"channel_id\":\"5\",\"data\":{\"type\":1,\"name\":\"vibecord\"}}\r\n",
            "--XyZ--\r\n"
        );

        assert!(matches!(
            Interaction::parse_for(APP, "multipart/form-data; boundary=\"XyZ\"", body.as_bytes()),
            Some(Interaction::ChatCommand { ref name, .. }) if name == "vibecord"
        ));
    }
}
