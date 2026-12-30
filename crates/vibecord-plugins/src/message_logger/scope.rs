use std::collections::HashSet;

use serde_json::Value;
use vibecord_plugin_api::{Dispatch, HookContext, PluginSettings, Snowflake};

use crate::{mutes::Mutes, terms};

const ONLY_LISTED: &str = "only";

#[derive(Default)]
pub(super) struct Scope {
    only_listed: bool,
    users: HashSet<Snowflake>,
    channels: HashSet<Snowflake>,
    servers: HashSet<Snowflake>,
    ignore_webhooks: bool,
    pub(super) ignore_muted: bool,
    mutes: Mutes,
}

fn is_webhook(message: &Value) -> bool {
    let of_interaction = ["interaction", "interaction_metadata"]
        .iter()
        .any(|key| message.get(key).is_some_and(|value| !value.is_null()));

    message
        .get("webhook_id")
        .is_some_and(|value| !value.is_null())
        && !of_interaction
}

impl Scope {
    pub(super) fn configure(&mut self, settings: &PluginSettings) {
        self.only_listed = settings.text("list_mode") == ONLY_LISTED;
        self.users = terms::ids(settings.text("users"));
        self.channels = terms::ids(settings.text("channels"));
        self.servers = terms::ids(settings.text("servers"));
        self.ignore_webhooks = settings.bool("ignore_webhooks");
        self.ignore_muted = settings.bool("ignore_muted");
    }

    pub(super) fn observe(&mut self, event: &Dispatch) {
        self.mutes.observe(event);
    }

    fn is_listed(
        &self,
        message: &Value,
        channel: Option<Snowflake>,
        guild: Option<Snowflake>,
    ) -> bool {
        let author = message
            .get("author")
            .and_then(|author| Snowflake::field(author, "id"));

        author.is_some_and(|author| self.users.contains(&author))
            || channel.is_some_and(|channel| {
                self.mutes
                    .lineage(channel)
                    .any(|channel| self.channels.contains(&channel))
            })
            || guild.is_some_and(|guild| self.servers.contains(&guild))
    }

    pub(super) fn excludes(&self, context: HookContext<'_>, message: &Value) -> bool {
        let channel = Snowflake::field(message, "channel_id");
        let guild = Snowflake::field(message, "guild_id")
            .or_else(|| channel.and_then(|channel| context.session.guild_of_channel(channel)));

        if self.ignore_webhooks && is_webhook(message) {
            return true;
        }

        if self.ignore_muted && self.mutes.is_muted(channel, guild, context.now) {
            return true;
        }

        self.is_listed(message, channel, guild) != self.only_listed
    }
}
