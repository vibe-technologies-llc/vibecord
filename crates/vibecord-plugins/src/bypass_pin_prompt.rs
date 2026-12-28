use vibecord_control::known::bypass_pin_prompt;
use vibecord_plugin_api::{Plugin, PluginMeta};

static META: PluginMeta = PluginMeta {
    id: bypass_pin_prompt::ID,
    name: "Bypass Pin Prompt",
    description: "Pins and unpins a message straight from its menu, without the confirmation \
                  dialog. Works through the in-client layer (the pin-prompt hook).",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[],
    chat_commands: &[],
    settings: &[],
};

pub struct BypassPinPrompt;

impl Plugin for BypassPinPrompt {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }
}
