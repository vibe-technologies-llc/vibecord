use vibecord_plugin_api::{Plugin, PluginMeta, SettingKind, SettingSpec};

static META: PluginMeta = PluginMeta {
    id: "loading-quotes",
    name: "Loading Quotes",
    description: "Shows quotes of vibecord's and your own on the loading screen instead of \
                  Discord's lines and tips. Works through the in-client layer (the \
                  loading-quotes hook).",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[],
    chat_commands: &[],
    settings: &[
        SettingSpec {
            key: "preset_quotes",
            description: "Include vibecord's own quotes.",
            kind: SettingKind::Bool { default: true },
        },
        SettingSpec {
            key: "discord_quotes",
            description: "Keep Discord's own loading lines and tips in the mix.",
            kind: SettingKind::Bool { default: false },
        },
        SettingSpec {
            key: "custom_quotes",
            description: "Quotes of your own, separated by |.",
            kind: SettingKind::Text { default: "" },
        },
    ],
};

pub struct LoadingQuotes;

impl Plugin for LoadingQuotes {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }
}
