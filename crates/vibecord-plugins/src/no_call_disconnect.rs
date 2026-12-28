use vibecord_control::known::no_call_disconnect;
use vibecord_plugin_api::{Plugin, PluginMeta};

static META: PluginMeta = PluginMeta {
    id: no_call_disconnect::ID,
    name: "No Call Disconnect",
    description: "Keeps you connected when Phoenix would time out a call because you are alone. \
                  Works through the in-client layer (the no-call-disconnect hook).",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[],
    chat_commands: &[],
    settings: &[],
};

pub struct NoCallDisconnect;

impl Plugin for NoCallDisconnect {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }
}
