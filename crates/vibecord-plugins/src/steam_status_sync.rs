use std::mem;

use serde_json::Value;
use vibecord_plugin_api::{
    Effect, GatewayCommand, Opcode, Options, Plugin, PluginMeta, PluginSettings, SettingSpec,
    SteamStatus,
};

use crate::presence;

const ONLINE: &str = "online";
const IDLE: &str = "idle";
const DND: &str = "dnd";
const INVISIBLE: &str = "invisible";

const STEAM_OPTIONS: Options = &[
    ("keep", "Leave Steam as it is"),
    ("online", "Online"),
    ("away", "Away"),
    ("busy", "Busy"),
    ("invisible", "Invisible"),
    ("offline", "Offline"),
];

const STEAM_STATUSES: [Option<SteamStatus>; 6] = [
    None,
    Some(SteamStatus::Online),
    Some(SteamStatus::Away),
    Some(SteamStatus::Busy),
    Some(SteamStatus::Invisible),
    Some(SteamStatus::Offline),
];

static META: PluginMeta = PluginMeta {
    id: "steam-status-sync",
    name: "Steam Status Sync",
    description: "Updates your Steam friends status when you change your Discord status, while Steam is already running.",
    authors: &["vibecord", "Equicord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[],
    chat_commands: &[],
    settings: &[
        SettingSpec::choice(
            ONLINE,
            "Steam status when Discord is Online.",
            "online",
            STEAM_OPTIONS,
        ),
        SettingSpec::choice(
            IDLE,
            "Steam status when Discord is Idle.",
            "away",
            STEAM_OPTIONS,
        ),
        SettingSpec::choice(
            DND,
            "Steam status when Discord is Do Not Disturb.",
            "busy",
            STEAM_OPTIONS,
        ),
        SettingSpec::choice(
            INVISIBLE,
            "Steam status when Discord is Invisible.",
            "invisible",
            STEAM_OPTIONS,
        ),
    ],
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DiscordStatus {
    Online,
    Idle,
    Dnd,
    Invisible,
}

impl DiscordStatus {
    fn parse(raw: &str) -> Option<Self> {
        match raw {
            ONLINE => Some(Self::Online),
            IDLE => Some(Self::Idle),
            DND => Some(Self::Dnd),
            INVISIBLE | "offline" => Some(Self::Invisible),
            _ => None,
        }
    }
}

pub struct SteamStatusSync {
    online: Option<SteamStatus>,
    idle: Option<SteamStatus>,
    dnd: Option<SteamStatus>,
    invisible: Option<SteamStatus>,
    last: Option<DiscordStatus>,
    effects: Vec<Effect>,
}

impl Default for SteamStatusSync {
    fn default() -> Self {
        Self {
            online: Some(SteamStatus::Online),
            idle: Some(SteamStatus::Away),
            dnd: Some(SteamStatus::Busy),
            invisible: Some(SteamStatus::Invisible),
            last: None,
            effects: Vec::new(),
        }
    }
}

impl SteamStatusSync {
    fn target(&self, status: DiscordStatus) -> Option<SteamStatus> {
        match status {
            DiscordStatus::Online => self.online,
            DiscordStatus::Idle => self.idle,
            DiscordStatus::Dnd => self.dnd,
            DiscordStatus::Invisible => self.invisible,
        }
    }
}

impl Plugin for SteamStatusSync {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn configure(&mut self, settings: &PluginSettings) {
        self.online = STEAM_STATUSES[settings.choice_index(ONLINE)];
        self.idle = STEAM_STATUSES[settings.choice_index(IDLE)];
        self.dnd = STEAM_STATUSES[settings.choice_index(DND)];
        self.invisible = STEAM_STATUSES[settings.choice_index(INVISIBLE)];
    }

    fn take_effects(&mut self) -> Vec<Effect> {
        mem::take(&mut self.effects)
    }

    fn wants_command(&self, op: Opcode) -> bool {
        op == Opcode::IDENTIFY || op == Opcode::PRESENCE_UPDATE
    }

    fn on_client_command(&mut self, command: &GatewayCommand) {
        let Some(presence) = presence::from_command(command) else {
            return;
        };
        let Some(status) = presence
            .get("status")
            .and_then(Value::as_str)
            .and_then(DiscordStatus::parse)
        else {
            return;
        };

        if command.op == Opcode::IDENTIFY {
            self.last = Some(status);
            return;
        }

        let previous = self.last.replace(status);

        if previous.is_some_and(|before| before != status)
            && let Some(target) = self.target(status)
        {
            self.effects.push(Effect::SteamStatus(target));
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::testing::{configured, reconfigure, steam_statuses};

    fn identify(status: &str) -> GatewayCommand {
        GatewayCommand {
            op: Opcode::IDENTIFY,
            data: json!({ "token": "t", "presence": { "status": status, "activities": [] } }),
        }
    }

    fn presence(status: &str, activities: Value) -> GatewayCommand {
        GatewayCommand {
            op: Opcode::PRESENCE_UPDATE,
            data: json!({ "status": status, "activities": activities }),
        }
    }

    #[test]
    fn steam_options_and_table_match_in_length() {
        assert_eq!(STEAM_OPTIONS.len(), STEAM_STATUSES.len());
    }

    #[test]
    fn baseline_from_identify_or_first_update_is_not_sent() {
        let mut from_identify = configured(SteamStatusSync::default(), json!({}));

        from_identify.on_client_command(&identify("online"));

        assert!(steam_statuses(&mut from_identify).is_empty());

        from_identify.on_client_command(&presence("dnd", json!([])));

        assert_eq!(steam_statuses(&mut from_identify), [SteamStatus::Busy]);

        from_identify.on_client_command(&identify("online"));

        assert!(steam_statuses(&mut from_identify).is_empty());

        let mut from_update = configured(SteamStatusSync::default(), json!({}));

        from_update.on_client_command(&presence("idle", json!([])));

        assert!(steam_statuses(&mut from_update).is_empty());

        from_update.on_client_command(&presence("online", json!([])));

        assert_eq!(steam_statuses(&mut from_update), [SteamStatus::Online]);
    }

    #[test]
    fn unchanged_missing_and_unknown_presences_queue_nothing() {
        let mut plugin = configured(SteamStatusSync::default(), json!({}));

        plugin.on_client_command(&identify("online"));
        plugin.on_client_command(&presence("online", json!([{ "type": 0, "name": "Game" }])));
        plugin.on_client_command(&presence("unknown", json!([])));
        plugin.on_client_command(&GatewayCommand {
            op: Opcode::PRESENCE_UPDATE,
            data: json!({ "activities": [] }),
        });

        assert!(steam_statuses(&mut plugin).is_empty());

        plugin.on_client_command(&presence("online", json!([])));

        assert!(steam_statuses(&mut plugin).is_empty());
    }

    #[test]
    fn each_default_mapping_and_offline_alias_send_the_expected_status() {
        let mut plugin = configured(SteamStatusSync::default(), json!({}));

        plugin.on_client_command(&identify("online"));
        plugin.on_client_command(&presence("idle", json!([])));
        plugin.on_client_command(&presence("dnd", json!([])));
        plugin.on_client_command(&presence("offline", json!([])));
        plugin.on_client_command(&presence("invisible", json!([])));
        plugin.on_client_command(&presence("online", json!([])));

        assert_eq!(
            steam_statuses(&mut plugin),
            [
                SteamStatus::Away,
                SteamStatus::Busy,
                SteamStatus::Invisible,
                SteamStatus::Online,
            ]
        );
    }

    #[test]
    fn keep_skips_the_effect_and_reconfiguring_applies_without_sending() {
        let mut plugin = configured(
            SteamStatusSync::default(),
            json!({ "idle": "keep", "dnd": "offline" }),
        );

        plugin.on_client_command(&identify("online"));
        plugin.on_client_command(&presence("idle", json!([])));

        assert!(steam_statuses(&mut plugin).is_empty());

        plugin.on_client_command(&presence("dnd", json!([])));

        assert_eq!(steam_statuses(&mut plugin), [SteamStatus::Offline]);

        reconfigure(&mut plugin, json!({ "online": "keep", "idle": "busy" }));

        assert!(steam_statuses(&mut plugin).is_empty());

        plugin.on_client_command(&presence("online", json!([])));

        assert!(steam_statuses(&mut plugin).is_empty());

        plugin.on_client_command(&presence("idle", json!([])));

        assert_eq!(steam_statuses(&mut plugin), [SteamStatus::Busy]);
    }
}
