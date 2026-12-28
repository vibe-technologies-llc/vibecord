use vibecord_control::known::fix_discord;
use vibecord_plugin_api::{Plugin, PluginMeta, SettingSpec};

static META: PluginMeta = PluginMeta {
    id: fix_discord::ID,
    name: "Fix Discord",
    description: "Fixes for Phoenix's own annoyances. Leaves the DM or group DM you have open out \
                  of the server rail's unread DM bubbles, so a message arriving in it no longer \
                  pops a bubble in and out, and keeps pending friend requests, message requests \
                  and Nitro offers out of the Home button's count, which reading never clears. \
                  Works through the in-client layer (the open-place, rail-dm-bubble and \
                  home-badge hooks).",
    authors: &["vibecord"],
    enabled_by_default: true,
    required: false,
    message_commands: &[],
    chat_commands: &[],
    settings: &[
        SettingSpec::bool(
            fix_discord::HIDE_OPEN_DM_BUBBLE,
            "Leave the DM you have open out of the rail's unread DM bubbles.",
            true,
        ),
        SettingSpec::bool(
            fix_discord::HIDE_PENDING_COUNT,
            "Keep pending friend requests, message requests and Nitro offers out \
                          of the Home button's count.",
            true,
        ),
    ],
};

pub struct FixDiscord;

impl Plugin for FixDiscord {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }
}
