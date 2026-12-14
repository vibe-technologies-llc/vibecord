use vibecord_plugin_api::{Plugin, PluginMeta, SettingKind, SettingSpec};

static META: PluginMeta = PluginMeta {
    id: "code-block-button",
    name: "Code Block Button",
    description: "Makes the code button of the text toolbar fence the selection in a ``` code \
                  block on lines of its own instead of wrapping it in single backticks, with \
                  the caret after the closing fence so Enter sends it, and takes the fences off \
                  again when the block is selected and clicked once more. Works through the \
                  in-client layer (the code-block-toggle and code-block-state hooks).",
    authors: &["vibecord"],
    enabled_by_default: true,
    required: false,
    message_commands: &[],
    chat_commands: &[],
    settings: &[SettingSpec {
        key: "detect_language",
        description: "Guess the language of the selected code and name it after the opening \
                      fence (```rust), so it is highlighted.",
        kind: SettingKind::Bool { default: true },
    }],
};

pub struct CodeBlockButton;

impl Plugin for CodeBlockButton {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }
}
