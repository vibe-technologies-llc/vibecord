use vibecord_plugin_api::{Plugin, PluginMeta, SettingKind, SettingSpec};

static META: PluginMeta = PluginMeta {
    id: "always-trust",
    name: "Always Trust",
    description: "Opens every link without asking whether you trust its site first, and downloads \
                  without the potentially dangerous download warning. Works through the in-client \
                  layer (the link-trust and download-trust hooks).",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[],
    chat_commands: &[],
    settings: &[
        SettingSpec {
            key: "domain",
            description: "Skip the warning before a masked link to a site you have not trusted.",
            kind: SettingKind::Bool { default: true },
        },
        SettingSpec {
            key: "file",
            description: "Skip the potentially dangerous download warning before a link to an \
                          executable or archive file.",
            kind: SettingKind::Bool { default: true },
        },
    ],
};

pub struct AlwaysTrust;

impl Plugin for AlwaysTrust {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }
}
