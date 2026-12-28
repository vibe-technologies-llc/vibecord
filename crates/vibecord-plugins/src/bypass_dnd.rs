use std::{collections::HashSet, mem};

use vibecord_plugin_api::{
    Dispatch, DispatchFlow, Effect, GatewayCommand, HookContext, Opcode, Plugin, PluginMeta,
    PluginSettings, SendFlow, SettingSpec, Snowflake,
};

use crate::{
    message_notice::{self, Incoming, Names},
    own_status::OwnStatus,
    pings, terms,
};

const USERS: &str = "users";
const CHANNELS: &str = "channels";
const SERVERS: &str = "servers";
const MENTIONS_ONLY: &str = "mentions_only";
const CREATE: &str = "MESSAGE_CREATE";

static META: PluginMeta = PluginMeta {
    id: "bypass-dnd",
    name: "Bypass Do Not Disturb",
    description: "While your status is Do Not Disturb, shows a desktop notification for messages \
                  from the users, channels and servers you list. Discord's own notifications \
                  still fire as Discord decides.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[],
    chat_commands: &[],
    settings: &[
        SettingSpec::text(USERS, "User ids that get through, separated by commas.", ""),
        SettingSpec::text(
            CHANNELS,
            "Channel ids that get through, separated by commas.",
            "",
        ),
        SettingSpec::text(
            SERVERS,
            "Server ids that get through, separated by commas.",
            "",
        ),
        SettingSpec::bool(
            MENTIONS_ONLY,
            "For listed channels and servers, only messages that mention you or everyone.",
            true,
        ),
    ],
};

#[derive(Default)]
pub struct BypassDnd {
    users: HashSet<Snowflake>,
    channels: HashSet<Snowflake>,
    servers: HashSet<Snowflake>,
    mentions_only: bool,
    status: OwnStatus,
    names: Names,
    effects: Vec<Effect>,
}

impl BypassDnd {
    fn listens(&self) -> bool {
        !(self.users.is_empty() && self.channels.is_empty() && self.servers.is_empty())
    }

    fn gets_through(&self, own: Option<Snowflake>, incoming: &Incoming<'_>) -> bool {
        if self.users.contains(&incoming.author) {
            return true;
        }

        let listed = self.channels.contains(&incoming.channel)
            || incoming
                .guild
                .is_some_and(|guild| self.servers.contains(&guild));

        listed
            && (!self.mentions_only
                || pings::mentions_everyone(incoming.message)
                || own.is_some_and(|own| pings::mentions_user(incoming.message, own)))
    }
}

impl Plugin for BypassDnd {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn configure(&mut self, settings: &PluginSettings) {
        self.users = terms::ids(settings.text(USERS));
        self.channels = terms::ids(settings.text(CHANNELS));
        self.servers = terms::ids(settings.text(SERVERS));
        self.mentions_only = settings.bool(MENTIONS_ONLY);
    }

    fn take_effects(&mut self) -> Vec<Effect> {
        mem::take(&mut self.effects)
    }

    fn wants_command(&self, op: Opcode) -> bool {
        OwnStatus::wants_command(op)
    }

    fn on_command(&mut self, _context: HookContext<'_>, command: &mut GatewayCommand) -> SendFlow {
        self.status.command(command);

        SendFlow::Forward
    }

    fn wants_dispatch(&self, name: &str) -> bool {
        OwnStatus::wants_dispatch(name)
            || (self.listens() && (name == CREATE || message_notice::NAME_EVENTS.contains(&name)))
    }

    fn on_dispatch(&mut self, context: HookContext<'_>, event: &mut Dispatch) -> DispatchFlow {
        self.status.dispatch(context.session, event);
        self.names.observe(event);

        if event.is(CREATE)
            && self.status.is_dnd()
            && let Some(incoming) = message_notice::incoming(context.session, &event.data)
            && self.gets_through(context.session.user_id, &incoming)
        {
            self.effects
                .push(Effect::Notify(incoming.notice(&self.names)));
        }

        DispatchFlow::Forward
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};
    use vibecord_plugin_api::Session;

    use super::*;
    use crate::testing::{configured, context, queued};

    fn session() -> Session {
        Session {
            user_id: Some(Snowflake(1)),
            ..Session::default()
        }
    }

    fn set_status(plugin: &mut BypassDnd, status: &str) {
        let session = session();
        let mut command = GatewayCommand {
            op: Opcode::PRESENCE_UPDATE,
            data: json!({ "status": status }),
        };

        assert!(plugin.wants_command(command.op));

        plugin.on_command(context(&session), &mut command);
    }

    fn receive(plugin: &mut BypassDnd, data: Value) -> usize {
        let session = session();

        plugin.on_dispatch(context(&session), &mut Dispatch::new(CREATE, None, data));

        queued(plugin).notices.len()
    }

    fn from(author: &str, channel: &str, guild: &str) -> Value {
        json!({ "channel_id": channel, "guild_id": guild, "author": { "id": author }, "content": "hi" })
    }

    #[test]
    fn a_listed_user_gets_through_only_in_do_not_disturb() {
        let mut plugin = configured(BypassDnd::default(), json!({ "users": "8" }));

        set_status(&mut plugin, "online");

        assert_eq!(receive(&mut plugin, from("8", "50", "60")), 0);

        set_status(&mut plugin, "dnd");

        assert_eq!(receive(&mut plugin, from("8", "50", "60")), 1);
        assert_eq!(receive(&mut plugin, from("9", "50", "60")), 0);
    }

    #[test]
    fn listed_places_need_a_mention_unless_told_otherwise() {
        let listed = json!({ "channels": "50", "servers": "61" });
        let mut plugin = configured(BypassDnd::default(), listed);
        let mut mention = from("9", "50", "60");
        let mut everyone = from("9", "55", "61");

        mention["mentions"] = json!([{ "id": "1" }]);
        everyone["mention_everyone"] = json!(true);
        set_status(&mut plugin, "dnd");

        assert_eq!(receive(&mut plugin, from("9", "50", "60")), 0);
        assert_eq!(receive(&mut plugin, mention), 1);
        assert_eq!(receive(&mut plugin, everyone), 1);

        let mut plugin = configured(
            BypassDnd::default(),
            json!({ "servers": "61", "mentions_only": false }),
        );

        set_status(&mut plugin, "dnd");

        assert_eq!(receive(&mut plugin, from("9", "55", "61")), 1);
        assert_eq!(receive(&mut plugin, from("9", "55", "62")), 0);
    }
}
