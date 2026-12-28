use vibecord_control::known::loading_quotes;
use vibecord_plugin_api::{Plugin, PluginMeta, SettingSpec};

static META: PluginMeta = PluginMeta {
    id: loading_quotes::ID,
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
        SettingSpec::bool(
            loading_quotes::PRESET_QUOTES,
            "Include vibecord's own quotes.",
            true,
        ),
        SettingSpec::bool(
            loading_quotes::DISCORD_QUOTES,
            "Keep Discord's own loading lines and tips in the mix.",
            false,
        ),
        SettingSpec::text(
            loading_quotes::CUSTOM_QUOTES,
            "Quotes of your own, separated by |.",
            "",
        ),
    ],
};

pub struct LoadingQuotes;

impl Plugin for LoadingQuotes {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }
}
