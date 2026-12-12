use vibecord_plugin_api::{Plugin, PluginMeta};

static META: PluginMeta = PluginMeta {
    id: "hide-open-dm-bubble",
    name: "Hide Open DM Bubble",
    description: "Leaves the DM or group DM you have open out of the server rail's unread DM \
                  bubbles, so a message arriving in it no longer pops a bubble in and out. Works \
                  through the in-client layer (the open-place and rail-dm-bubble hooks).",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[],
    chat_commands: &[],
    settings: &[],
};

pub struct HideOpenDmBubble;

impl Plugin for HideOpenDmBubble {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }
}
