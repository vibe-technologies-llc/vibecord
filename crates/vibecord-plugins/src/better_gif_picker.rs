use vibecord_plugin_api::{Plugin, PluginMeta, SettingSpec};

static META: PluginMeta = PluginMeta {
    id: "better-gif-picker",
    name: "Better GIF Picker",
    description: "Opens the GIF picker on your favourites instead of the trending and category \
                  tiles, and can keep it open after a GIF is sent. Works through the in-client \
                  layer (the gif-picker-favourites and gif-picker-keep-open hooks).",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[],
    chat_commands: &[],
    settings: &[SettingSpec::bool(
        "keep_open",
        "Open the GIF picker again right after a GIF from it is sent.",
        false,
    )],
};

pub struct BetterGifPicker;

impl Plugin for BetterGifPicker {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }
}
