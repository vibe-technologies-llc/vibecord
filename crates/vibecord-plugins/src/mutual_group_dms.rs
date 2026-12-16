use std::collections::{BTreeSet, HashMap};

use serde_json::Value;
use vibecord_plugin_api::{
    CommandReply, Dispatch, DispatchFlow, HookContext, MessageCommand, MessageInvocation, Plugin,
    PluginMeta, Snowflake,
};
use vibecord_surface::Surface;

const MUTUAL_GROUPS: &str = "Mutual Group DMs";
const GROUP_DM: u64 = 3;
const MAX_LISTED: usize = 25;
const MAX_MEMBERS_SHOWN: usize = 6;
const WATCHED: &[&str] = &[
    "READY",
    "CHANNEL_CREATE",
    "CHANNEL_UPDATE",
    "CHANNEL_DELETE",
    "CHANNEL_RECIPIENT_ADD",
    "CHANNEL_RECIPIENT_REMOVE",
];
const UNAVAILABLE: &str =
    "Discord no longer has this message (it was deleted, or fetching it failed).";

static META: PluginMeta = PluginMeta {
    id: "mutual-group-dms",
    name: "Mutual Group DMs",
    description: "Adds Mutual Group DMs to the Apps menu: the group DMs you share with a message's author.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[MessageCommand {
        name: MUTUAL_GROUPS,
        description: "Lists the group DMs you share with the author.",
        icon: None,
    }],
    chat_commands: &[],
    settings: &[],
};

struct Group {
    name: Option<String>,
    members: BTreeSet<Snowflake>,
}

pub struct MutualGroupDms {
    link_host: String,
    groups: HashMap<Snowflake, Group>,
}

fn members(channel: &Value) -> BTreeSet<Snowflake> {
    let listed = |key: &str| {
        channel
            .get(key)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
    };

    listed("recipient_ids")
        .filter_map(Snowflake::from_json)
        .chain(listed("recipients").filter_map(|user| Snowflake::field(user, "id")))
        .collect()
}

impl MutualGroupDms {
    pub fn new(surface: &Surface) -> Self {
        Self {
            link_host: surface.links.canonical.clone(),
            groups: HashMap::new(),
        }
    }

    fn learn(&mut self, channel: &Value) {
        let Some(id) = Snowflake::field(channel, "id") else {
            return;
        };

        if channel.get("type").and_then(Value::as_u64) != Some(GROUP_DM) {
            return;
        }

        let name = channel
            .get("name")
            .and_then(Value::as_str)
            .filter(|name| !name.is_empty())
            .map(str::to_owned);

        self.groups.insert(
            id,
            Group {
                name,
                members: members(channel),
            },
        );
    }

    fn recipient(&mut self, event: &Value, added: bool) {
        let channel = Snowflake::field(event, "channel_id");
        let user = event
            .get("user")
            .and_then(|user| Snowflake::field(user, "id"));

        if let (Some(group), Some(user)) = (
            channel.and_then(|channel| self.groups.get_mut(&channel)),
            user,
        ) {
            if added {
                group.members.insert(user);
            } else {
                group.members.remove(&user);
            }
        }
    }

    fn describe(&self, id: Snowflake, group: &Group, author: Snowflake) -> String {
        let others: Vec<String> = group
            .members
            .iter()
            .filter(|member| **member != author)
            .take(MAX_MEMBERS_SHOWN)
            .map(|member| format!("<@{member}>"))
            .collect();
        let more = group.members.len().saturating_sub(others.len() + 1);
        let title = group.name.as_deref().unwrap_or("Unnamed group");
        let mut line = format!(
            "[{title}](<https://{}/channels/@me/{id}>) · <@{author}>",
            self.link_host
        );

        for other in others {
            line.push_str(", ");
            line.push_str(&other);
        }

        if more > 0 {
            line.push_str(&format!(" and {more} more"));
        }

        line
    }
}

impl Plugin for MutualGroupDms {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn wants_dispatch(&self, name: &str) -> bool {
        WATCHED.contains(&name)
    }

    fn on_dispatch(&mut self, _context: HookContext<'_>, event: &mut Dispatch) -> DispatchFlow {
        match event.name.as_str() {
            "READY" => {
                self.groups.clear();

                let channels = event
                    .data
                    .get("private_channels")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();

                for channel in &channels {
                    self.learn(channel);
                }
            }

            "CHANNEL_DELETE" => {
                if let Some(id) = Snowflake::field(&event.data, "id") {
                    self.groups.remove(&id);
                }
            }

            "CHANNEL_RECIPIENT_ADD" => self.recipient(&event.data, true),
            "CHANNEL_RECIPIENT_REMOVE" => self.recipient(&event.data, false),
            _ => self.learn(&event.data),
        }

        DispatchFlow::Forward
    }

    fn on_message_command(
        &mut self,
        context: HookContext<'_>,
        invocation: &MessageInvocation<'_>,
    ) -> CommandReply {
        let Some(author) = invocation
            .message
            .and_then(|message| message.get("author"))
            .and_then(|author| Snowflake::field(author, "id"))
        else {
            return CommandReply::text(UNAVAILABLE);
        };

        if context.session.is_self(author) {
            return CommandReply::text("That is your own message.");
        }

        let mut shared: Vec<(Snowflake, &Group)> = self
            .groups
            .iter()
            .filter(|(_, group)| group.members.contains(&author))
            .map(|(id, group)| (*id, group))
            .collect();

        if shared.is_empty() {
            return CommandReply::text(format!("You share no group DMs with <@{author}>."));
        }

        shared.sort_by_key(|(id, group)| (group.name.clone(), *id));

        let count = shared.len();
        let noun = if count == 1 { "group DM" } else { "group DMs" };
        let mut lines = vec![format!("**{count} {noun} with <@{author}>**")];

        lines.extend(
            shared
                .iter()
                .take(MAX_LISTED)
                .map(|(id, group)| self.describe(*id, group, author)),
        );

        if count > MAX_LISTED {
            lines.push(format!("-# and {} more", count - MAX_LISTED));
        }

        CommandReply::text(lines.join("\n"))
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use vibecord_plugin_api::Session;

    use super::*;
    use crate::testing::context;

    fn run(plugin: &mut MutualGroupDms, name: &str, data: Value) {
        let session = Session::default();
        let mut event = Dispatch::new(name, Some(1), data);

        plugin.on_dispatch(context(&session), &mut event);
    }

    fn ask(plugin: &mut MutualGroupDms, author: &str) -> String {
        let session = Session {
            user_id: Some(Snowflake(1)),
            ..Session::default()
        };
        let message = json!({ "id": "9", "author": { "id": author } });

        plugin
            .on_message_command(
                context(&session),
                &MessageInvocation {
                    command: MUTUAL_GROUPS,
                    message_id: Snowflake(9),
                    channel_id: Snowflake(5),
                    guild_id: None,
                    message: Some(&message),
                },
            )
            .content
    }

    #[test]
    fn groups_follow_ready_and_recipient_events() {
        let mut plugin = MutualGroupDms::new(&Surface::default());

        run(
            &mut plugin,
            "READY",
            json!({
                "private_channels": [
                    { "id": "100", "type": 3, "name": "Climbing", "recipient_ids": ["2", "3"] },
                    { "id": "101", "type": 3, "recipients": [{ "id": "2" }] },
                    { "id": "102", "type": 1, "recipient_ids": ["2"] },
                ],
            }),
        );
        run(
            &mut plugin,
            "CHANNEL_RECIPIENT_ADD",
            json!({ "channel_id": "101", "user": { "id": "4" } }),
        );
        run(
            &mut plugin,
            "CHANNEL_RECIPIENT_REMOVE",
            json!({ "channel_id": "100", "user": { "id": "3" } }),
        );

        assert_eq!(
            ask(&mut plugin, "2"),
            "**2 group DMs with <@2>**\n[Unnamed group](<https://discord.com/channels/@me/101>) · <@2>, <@4>\n[Climbing](<https://discord.com/channels/@me/100>) · <@2>"
        );
        assert_eq!(ask(&mut plugin, "3"), "You share no group DMs with <@3>.");
        assert_eq!(ask(&mut plugin, "1"), "That is your own message.");

        run(
            &mut plugin,
            "CHANNEL_DELETE",
            json!({ "id": "101", "type": 3 }),
        );

        assert!(ask(&mut plugin, "2").starts_with("**1 group DM with"));
    }
}
