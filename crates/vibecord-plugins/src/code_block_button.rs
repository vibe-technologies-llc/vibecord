use vibecord_plugin_api::{Plugin, PluginMeta};

static META: PluginMeta = PluginMeta {
    id: "code-block-button",
    name: "Code Block Button",
    description: "Makes the code button of the text toolbar fence the selection in a ``` code \
                  block on lines of its own instead of wrapping it in single backticks, and \
                  takes the fences off again on a second click. Works through the in-client \
                  layer (the code-block-toggle and code-block-state hooks).",
    authors: &["vibecord"],
    enabled_by_default: true,
    required: false,
    message_commands: &[],
    chat_commands: &[],
    settings: &[],
};

pub struct CodeBlockButton;

impl Plugin for CodeBlockButton {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }
}
