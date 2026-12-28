use vibecord_control::known::no_system_badge;
use vibecord_plugin_api::{Plugin, PluginMeta};

static META: PluginMeta = PluginMeta {
    id: no_system_badge::ID,
    name: "No System Badge",
    description: "Keeps the unread count and dot off Discord's taskbar and dock icon. Works \
                  through the in-client layer (the system-badge hook).",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[],
    chat_commands: &[],
    settings: &[],
};

pub struct NoSystemBadge;

impl Plugin for NoSystemBadge {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }
}
