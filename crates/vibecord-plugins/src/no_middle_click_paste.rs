use vibecord_control::known::no_middle_click_paste;
use vibecord_plugin_api::{Plugin, PluginMeta};

static META: PluginMeta = PluginMeta {
    id: no_middle_click_paste::ID,
    name: "No Middle Click Paste",
    description: "Keeps a middle click from pasting the text you last selected into the message \
                  box and other text boxes. Works through the in-client layer (the \
                  primary-paste hook).",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[],
    chat_commands: &[],
    settings: &[],
};

pub struct NoMiddleClickPaste;

impl Plugin for NoMiddleClickPaste {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }
}
