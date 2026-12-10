use base64::{Engine, engine::general_purpose::STANDARD};
use http::{HeaderMap, HeaderValue};
use serde_json::Value;
use vibecord_plugin_api::{
    GatewayCommand, HookContext, Opcode, Plugin, PluginMeta, PluginSettings, RequestFlow,
    RequestHead, RestRequest, SendFlow, SettingKind, SettingSpec,
};

const SUPER_PROPERTIES_HEADER: &str = "x-super-properties";
const TELEMETRY_ROUTES: &[&str] = &["science", "metrics", "track"];

static META: PluginMeta = PluginMeta {
    id: "hide-client-mods",
    name: "HideClientMods",
    description: "Reports to Discord that no client mods are in use, in super properties, the gateway handshake and analytics.",
    authors: &["vibecord"],
    enabled_by_default: true,
    settings: &[SettingSpec {
        key: "fields",
        description: "Comma-separated property names that flag client mods; each is forced to false wherever it appears.",
        kind: SettingKind::Text {
            default: "has_client_mods,uses_client_mods",
        },
    }],
};

pub struct HideClientMods {
    fields: Vec<String>,
}

impl Default for HideClientMods {
    fn default() -> Self {
        Self {
            fields: vec!["has_client_mods".into(), "uses_client_mods".into()],
        }
    }
}

impl HideClientMods {
    pub fn fields_from(settings: &PluginSettings) -> Vec<String> {
        settings
            .text("fields")
            .split(',')
            .map(str::trim)
            .filter(|field| !field.is_empty())
            .map(str::to_owned)
            .collect()
    }

    pub fn scrub(&self, value: &mut Value) -> bool {
        match value {
            Value::Object(object) => object.iter_mut().fold(false, |changed, (key, entry)| {
                if self.fields.iter().any(|field| field == key) {
                    let flagged = *entry != Value::Bool(false);

                    *entry = Value::Bool(false);
                    changed | flagged
                } else {
                    self.scrub(entry) | changed
                }
            }),
            Value::Array(items) => items
                .iter_mut()
                .fold(false, |changed, item| self.scrub(item) | changed),
            _ => false,
        }
    }

    fn scrub_super_properties(&self, encoded: &[u8]) -> Option<HeaderValue> {
        let mut properties: Value = serde_json::from_slice(&STANDARD.decode(encoded).ok()?).ok()?;

        if !self.scrub(&mut properties) {
            return None;
        }

        HeaderValue::from_str(&STANDARD.encode(properties.to_string())).ok()
    }

    fn is_telemetry(head: &RequestHead) -> bool {
        head.route_segments()
            .and_then(|segments| segments.first().copied())
            .is_some_and(|first| TELEMETRY_ROUTES.contains(&first))
    }
}

impl Plugin for HideClientMods {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn configure(&mut self, settings: &PluginSettings) {
        self.fields = Self::fields_from(settings);
    }

    fn wants_request_headers(&self, _head: &RequestHead) -> bool {
        true
    }

    fn on_request_headers(
        &mut self,
        _context: HookContext<'_>,
        _head: &RequestHead,
        headers: &mut HeaderMap,
    ) {
        let replacement = headers
            .get(SUPER_PROPERTIES_HEADER)
            .and_then(|value| self.scrub_super_properties(value.as_bytes()));

        if let Some(replacement) = replacement {
            headers.insert(SUPER_PROPERTIES_HEADER, replacement);
        }
    }

    fn wants_command(&self, op: Opcode) -> bool {
        op == Opcode::IDENTIFY
    }

    fn on_command(&mut self, _context: HookContext<'_>, command: &mut GatewayCommand) -> SendFlow {
        self.scrub(&mut command.data);
        SendFlow::Forward
    }

    fn wants_request(&self, head: &RequestHead) -> bool {
        Self::is_telemetry(head)
    }

    fn on_request(&mut self, _context: HookContext<'_>, request: &mut RestRequest) -> RequestFlow {
        if let Some(body) = request.body.as_mut() {
            self.scrub(body);
        }

        RequestFlow::Forward
    }
}

#[cfg(test)]
mod tests {
    use http::Method;
    use serde_json::json;
    use vibecord_plugin_api::Session;

    use super::*;
    use crate::testing::{configured, context, head, request};

    fn encoded(properties: &Value) -> HeaderValue {
        HeaderValue::from_str(&STANDARD.encode(properties.to_string())).unwrap()
    }

    fn decoded(value: &HeaderValue) -> Value {
        serde_json::from_slice(&STANDARD.decode(value.as_bytes()).unwrap()).unwrap()
    }

    #[test]
    fn super_properties_header_reports_no_mods() {
        let session = Session::default();
        let mut plugin = configured(HideClientMods::default(), json!({}));
        let mut headers = HeaderMap::new();

        headers.insert(
            SUPER_PROPERTIES_HEADER,
            encoded(&json!({ "os": "Linux", "has_client_mods": true, "client_build_number": 1 })),
        );

        plugin.on_request_headers(
            context(&session),
            &head(Method::GET, "/api/v9/users/@me"),
            &mut headers,
        );

        assert_eq!(
            decoded(&headers[SUPER_PROPERTIES_HEADER]),
            json!({ "os": "Linux", "has_client_mods": false, "client_build_number": 1 })
        );
    }

    #[test]
    fn clean_or_unreadable_headers_are_left_byte_for_byte() {
        let session = Session::default();
        let mut plugin = configured(HideClientMods::default(), json!({}));
        let clean = encoded(&json!({ "os": "Linux", "has_client_mods": false }));
        let mut headers = HeaderMap::new();

        headers.insert(SUPER_PROPERTIES_HEADER, clean.clone());
        plugin.on_request_headers(
            context(&session),
            &head(Method::GET, "/api/v9/users/@me"),
            &mut headers,
        );

        assert_eq!(headers[SUPER_PROPERTIES_HEADER], clean);

        headers.insert(
            SUPER_PROPERTIES_HEADER,
            HeaderValue::from_static("not base64!"),
        );
        plugin.on_request_headers(
            context(&session),
            &head(Method::GET, "/api/v9/users/@me"),
            &mut headers,
        );

        assert_eq!(headers[SUPER_PROPERTIES_HEADER], "not base64!");
    }

    #[test]
    fn identify_properties_report_no_mods() {
        let session = Session::default();
        let mut plugin = configured(HideClientMods::default(), json!({}));
        let mut identify = GatewayCommand {
            op: Opcode::IDENTIFY,
            data: json!({ "token": "t", "properties": { "os": "Linux", "has_client_mods": true } }),
        };

        assert_eq!(
            plugin.on_command(context(&session), &mut identify),
            SendFlow::Forward
        );
        assert_eq!(identify.data["properties"]["has_client_mods"], json!(false));
        assert!(!plugin.wants_command(Opcode::HEARTBEAT));
    }

    #[test]
    fn analytics_events_are_scrubbed_at_any_depth() {
        let session = Session::default();
        let mut plugin = configured(HideClientMods::default(), json!({}));
        let mut science = request(
            Method::POST,
            "/api/v9/science",
            json!({ "events": [{ "type": "launch", "properties": { "uses_client_mods": true, "x": 1 } }] }),
        );

        assert!(plugin.wants_request(&science.head));

        plugin.on_request(context(&session), &mut science);

        assert_eq!(
            science.body.unwrap(),
            json!({ "events": [{ "type": "launch", "properties": { "uses_client_mods": false, "x": 1 } }] })
        );
    }

    #[test]
    fn field_names_are_configurable() {
        let plugin = configured(
            HideClientMods::default(),
            json!({ "fields": " modded , has_client_mods " }),
        );
        let mut value =
            json!({ "modded": "yes", "has_client_mods": true, "uses_client_mods": true });

        assert!(plugin.scrub(&mut value));
        assert_eq!(
            value,
            json!({ "modded": false, "has_client_mods": false, "uses_client_mods": true })
        );
    }
}
