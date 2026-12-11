use vibecord_plugin_api::{Plugin, PluginMeta};

static META: PluginMeta = PluginMeta {
    id: "always-trust",
    name: "Always Trust",
    description: "Opens every link without asking whether you trust its site first. Works through \
                  the in-client layer (the link-trust hook).",
    authors: &["vibecord"],
    enabled_by_default: false,
    message_commands: &[],
    chat_commands: &[],
    settings: &[],
};

pub struct AlwaysTrust;

impl Plugin for AlwaysTrust {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }
}
