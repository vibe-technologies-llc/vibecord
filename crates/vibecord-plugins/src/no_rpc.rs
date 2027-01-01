use vibecord_plugin_api::{Plugin, PluginMeta};

static META: PluginMeta = PluginMeta {
    id: "no-rpc",
    name: "No RPC",
    description: "Keeps Discord from opening its local RPC server, so no program on this computer \
                  can set an activity, read who is signed in or push invites through it. Games \
                  and programs can no longer show an activity, and links from a browser page \
                  that open in the app may stop working. Linux only, through the library \
                  vibecord preloads; takes effect at the next launch.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[],
    chat_commands: &[],
    settings: &[],
};

pub struct NoRpc;

impl Plugin for NoRpc {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn refuses_local_rpc(&self) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use vibecord_surface::Surface;

    use crate::builtin;

    #[test]
    fn only_no_rpc_refuses_local_rpc_and_it_starts_off() {
        let refusing: Vec<_> = builtin(&Surface::default())
            .iter()
            .filter(|plugin| plugin.refuses_local_rpc())
            .map(|plugin| (plugin.meta().id, plugin.meta().enabled_by_default))
            .collect();

        assert_eq!(refusing, vec![("no-rpc", false)]);
    }
}
