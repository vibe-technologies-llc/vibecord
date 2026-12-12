use serde_json::Value;
use vibecord_plugin_api::{
    GatewayCommand, HookContext, Opcode, Plugin, PluginMeta, PluginSettings, SendFlow, SettingKind,
    SettingSpec,
};

static META: PluginMeta = PluginMeta {
    id: "platform-spoof",
    name: "Platform Spoof",
    description: "Reports a different platform when connecting, changing the device indicator others see.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[],
    chat_commands: &[],
    settings: &[SettingSpec {
        key: "platform",
        description: "Platform to present as.",
        kind: SettingKind::Choice {
            default: "android",
            options: &[
                "desktop",
                "web",
                "android",
                "ios",
                "xbox",
                "playstation",
                "vr",
            ],
        },
    }],
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Identity {
    browser: &'static str,
    os: Option<&'static str>,
}

impl Identity {
    fn for_platform(platform: &str) -> Self {
        let (browser, os) = match platform {
            "desktop" => ("Discord Client", None),
            "web" => ("Discord Web", None),
            "ios" => ("Discord iOS", Some("iOS")),
            "xbox" => ("Discord Embedded", Some("Xbox")),
            "playstation" => ("Discord Embedded", Some("Playstation")),
            "vr" => ("Discord VR", None),
            _ => ("Discord Android", Some("Android")),
        };

        Self { browser, os }
    }
}

pub struct PlatformSpoof {
    identity: Identity,
}

impl Default for PlatformSpoof {
    fn default() -> Self {
        Self {
            identity: Identity::for_platform("android"),
        }
    }
}

impl Plugin for PlatformSpoof {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn configure(&mut self, settings: &PluginSettings) {
        self.identity = Identity::for_platform(settings.text("platform"));
    }

    fn wants_command(&self, op: Opcode) -> bool {
        op == Opcode::IDENTIFY
    }

    fn on_command(&mut self, _context: HookContext<'_>, command: &mut GatewayCommand) -> SendFlow {
        if let Some(properties) = command
            .data
            .get_mut("properties")
            .and_then(Value::as_object_mut)
        {
            properties.insert("browser".into(), self.identity.browser.into());

            if let Some(os) = self.identity.os {
                properties.insert("os".into(), os.into());
            }
        }

        SendFlow::Forward
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use vibecord_plugin_api::Session;

    use super::*;
    use crate::testing::{configured, context};

    #[test]
    fn rewrites_identify_properties() {
        let session = Session::default();
        let mut plugin = configured(PlatformSpoof::default(), json!({ "platform": "ios" }));
        let mut identify = GatewayCommand {
            op: Opcode::IDENTIFY,
            data: json!({ "token": "t", "properties": { "os": "Linux", "browser": "Discord Client" } }),
        };

        assert_eq!(
            plugin.on_command(context(&session), &mut identify),
            SendFlow::Forward
        );
        assert_eq!(
            identify.data["properties"],
            json!({ "os": "iOS", "browser": "Discord iOS" })
        );
        assert!(!plugin.wants_command(Opcode::HEARTBEAT));
    }
}
