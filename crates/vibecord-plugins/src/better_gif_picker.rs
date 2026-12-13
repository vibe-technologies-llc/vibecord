use vibecord_plugin_api::{Plugin, PluginMeta};

static META: PluginMeta = PluginMeta {
    id: "better-gif-picker",
    name: "Better GIF Picker",
    description: "Opens the GIF picker on your favourites instead of the trending and category \
                  tiles. Works through the in-client layer (the gif-picker-favourites hook).",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[],
    chat_commands: &[],
    settings: &[],
};

pub struct BetterGifPicker;

impl Plugin for BetterGifPicker {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }
}
