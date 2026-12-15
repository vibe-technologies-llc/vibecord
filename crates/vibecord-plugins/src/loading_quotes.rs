use vibecord_plugin_api::{Plugin, PluginMeta, SettingSpec};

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
        SettingSpec::bool("preset_quotes", "Include vibecord's own quotes.", true),
        SettingSpec::bool(
            "discord_quotes",
            "Keep Discord's own loading lines and tips in the mix.",
            false,
        ),
        SettingSpec::text("custom_quotes", "Quotes of your own, separated by |.", ""),
    ],
};

pub struct LoadingQuotes;

impl Plugin for LoadingQuotes {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }
}
