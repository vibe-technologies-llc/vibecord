use std::collections::HashMap;

use serde_json::{Value, json};
use vibecord_plugin_api::Snowflake;

const ROLE_OVERWRITE: u64 = 0;
const MEMBER_OVERWRITE: u64 = 1;

pub const PERMISSION_NAMES: &[(u32, &str)] = &[
    (0, "Create Invite"),
    (1, "Kick Members"),
    (2, "Ban Members"),
    (3, "Administrator"),
    (4, "Manage Channels"),
    (5, "Manage Server"),
    (6, "Add Reactions"),
    (7, "View Audit Log"),
    (8, "Priority Speaker"),
    (9, "Video"),
    (10, "View Channels"),
    (11, "Send Messages"),
    (12, "Send Text-to-Speech Messages"),
    (13, "Manage Messages"),
    (14, "Embed Links"),
    (15, "Attach Files"),
    (16, "Read Message History"),
    (17, "Mention Everyone"),
    (18, "Use External Emojis"),
    (19, "View Server Insights"),
    (20, "Connect"),
    (21, "Speak"),
    (22, "Mute Members"),
    (23, "Deafen Members"),
    (24, "Move Members"),
    (25, "Use Voice Activity"),
    (26, "Change Nickname"),
    (27, "Manage Nicknames"),
    (28, "Manage Roles"),
    (29, "Manage Webhooks"),
    (30, "Manage Expressions"),
    (31, "Use Application Commands"),
    (32, "Request to Speak"),
    (33, "Manage Events"),
    (34, "Manage Threads"),
    (35, "Create Public Threads"),
    (36, "Create Private Threads"),
    (37, "Use External Stickers"),
    (38, "Send Messages in Threads"),
    (39, "Use Activities"),
    (40, "Time Out Members"),
    (41, "View Creator Monetization Analytics"),
    (42, "Use Soundboard"),
    (43, "Create Expressions"),
    (44, "Create Events"),
    (45, "Use External Sounds"),
    (46, "Send Voice Messages"),
    (48, "Set Voice Channel Status"),
    (49, "Create Polls"),
    (50, "Use External Apps"),
    (51, "Pin Messages"),
    (52, "Bypass Slowmode"),
];
pub const ADMINISTRATOR: u64 = 1 << 3;
pub const MANAGE_CHANNELS: u64 = 1 << 4;
pub const SEND_MESSAGES: u64 = 1 << 11;
pub const SEND_MESSAGES_IN_THREADS: u64 = 1 << 38;
pub const MEMBERSHIP_DISPATCHES: &[&str] = &[
    "GUILD_UPDATE",
    "GUILD_ROLE_CREATE",
    "GUILD_ROLE_UPDATE",
    "GUILD_ROLE_DELETE",
    "GUILD_MEMBER_UPDATE",
];
pub const CHANNEL_DISPATCHES: &[&str] = &[
    "READY",
    "GUILD_CREATE",
    "CHANNEL_CREATE",
    "CHANNEL_UPDATE",
    "CHANNEL_DELETE",
    "THREAD_CREATE",
];
const THREAD_TYPES: &[u64] = &[10, 11, 12];

pub fn every_permission() -> u64 {
    PERMISSION_NAMES
        .iter()
        .fold(0, |all, (bit, _)| all | (1 << bit))
}

pub fn bits(object: &Value, key: &str) -> u64 {
    object
        .get(key)
        .and_then(|value| match value {
            Value::String(text) => text.parse().ok(),
            other => other.as_u64(),
        })
        .unwrap_or(0)
}

pub struct Member {
    pub id: Snowflake,
    pub roles: Vec<Snowflake>,
}

pub fn server_permissions(guild: &Value, guild_id: Snowflake, member: &Member) -> u64 {
    let roles = guild
        .get("roles")
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice);

    let permissions = roles
        .iter()
        .filter(|role| {
            Snowflake::field(role, "id")
                .is_some_and(|id| id == guild_id || member.roles.contains(&id))
        })
        .fold(0, |granted, role| granted | bits(role, "permissions"));

    let owner = Snowflake::field(guild, "owner_id") == Some(member.id);

    if owner || permissions & ADMINISTRATOR != 0 {
        every_permission()
    } else {
        permissions
    }
}

pub fn channel_permissions(
    base: u64,
    channel: &Value,
    guild_id: Snowflake,
    member: &Member,
) -> u64 {
    if base & ADMINISTRATOR != 0 || base == every_permission() {
        return base;
    }

    let overwrites = channel
        .get("permission_overwrites")
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice);
    let overwrite = |matches: &dyn Fn(Snowflake, u64) -> bool| {
        overwrites
            .iter()
            .filter(|overwrite| {
                let kind = overwrite.get("type").and_then(|kind| match kind {
                    Value::String(text) => text.parse().ok(),
                    other => other.as_u64(),
                });

                Snowflake::field(overwrite, "id")
                    .zip(kind)
                    .is_some_and(|(id, kind)| matches(id, kind))
            })
            .fold((0, 0), |(allow, deny), overwrite| {
                (
                    allow | bits(overwrite, "allow"),
                    deny | bits(overwrite, "deny"),
                )
            })
    };

    let mut permissions = base;

    for (allow, deny) in [
        overwrite(&|id, kind| kind == ROLE_OVERWRITE && id == guild_id),
        overwrite(&|id, kind| kind == ROLE_OVERWRITE && member.roles.contains(&id)),
        overwrite(&|id, kind| kind == MEMBER_OVERWRITE && id == member.id),
    ] {
        permissions = (permissions & !deny) | allow;
    }

    permissions
}

#[derive(Default)]
struct Guild {
    info: Value,
    own_roles: Option<Vec<Snowflake>>,
}

#[derive(Default)]
pub struct Memberships {
    guilds: HashMap<Snowflake, Guild>,
}

fn property<'a>(guild: &'a Value, key: &str) -> Option<&'a Value> {
    guild.get(key).or_else(|| guild.get("properties")?.get(key))
}

pub fn roles_of(member: &Value) -> Vec<Snowflake> {
    member
        .get("roles")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Snowflake::from_json)
        .collect()
}

fn own_roles<'a>(
    own: Snowflake,
    members: impl IntoIterator<Item = &'a Value>,
) -> Option<Vec<Snowflake>> {
    members
        .into_iter()
        .find(|member| {
            Snowflake::field(member, "user_id").or_else(|| {
                member
                    .get("user")
                    .and_then(|user| Snowflake::field(user, "id"))
            }) == Some(own)
        })
        .map(roles_of)
}

impl Memberships {
    pub fn clear(&mut self) {
        self.guilds.clear();
    }

    pub fn learn_guild(&mut self, own: Snowflake, guild: &Value, merged: Option<&Value>) {
        let Some(id) = Snowflake::field(guild, "id") else {
            return;
        };
        let known = self.guilds.entry(id).or_default();

        if !known.info.is_object() {
            known.info = json!({});
        }

        for key in ["owner_id", "roles"] {
            if let Some(value) = property(guild, key) {
                known.info[key] = value.clone();
            }
        }

        let members = [guild.get("members"), merged]
            .into_iter()
            .filter_map(|list| list?.as_array())
            .flatten();

        if let Some(roles) = own_roles(own, members) {
            known.own_roles = Some(roles);
        }
    }

    pub fn change(&mut self, own: Snowflake, name: &str, data: &Value) {
        match name {
            "GUILD_UPDATE" => self.learn_guild(own, data, None),
            "GUILD_ROLE_CREATE" | "GUILD_ROLE_UPDATE" => self.change_role(data, false),
            "GUILD_ROLE_DELETE" => self.change_role(data, true),

            "GUILD_MEMBER_UPDATE" => {
                let is_self = data
                    .get("user")
                    .and_then(|user| Snowflake::field(user, "id"))
                    == Some(own);

                if is_self
                    && let Some(guild) =
                        Snowflake::field(data, "guild_id").and_then(|id| self.guilds.get_mut(&id))
                {
                    guild.own_roles = Some(roles_of(data));
                }
            }

            _ => {}
        }
    }

    fn change_role(&mut self, data: &Value, deleted: bool) {
        let Some(guild) =
            Snowflake::field(data, "guild_id").and_then(|id| self.guilds.get_mut(&id))
        else {
            return;
        };
        let Some(role) = Snowflake::field(data, "role_id").or_else(|| {
            data.get("role")
                .and_then(|role| Snowflake::field(role, "id"))
        }) else {
            return;
        };
        let Some(roles) = guild.info.get_mut("roles").and_then(Value::as_array_mut) else {
            return;
        };

        roles.retain(|known| Snowflake::field(known, "id") != Some(role));

        if !deleted && let Some(role) = data.get("role") {
            roles.push(role.clone());
        }
    }

    pub fn in_channel(&self, own: Snowflake, guild: Snowflake, channel: &Value) -> Option<u64> {
        let known = self.guilds.get(&guild)?;

        if Snowflake::field(&known.info, "owner_id") == Some(own) {
            return Some(every_permission());
        }

        known.info.get("roles")?;

        let member = Member {
            id: own,
            roles: known.own_roles.clone()?,
        };
        let base = server_permissions(&known.info, guild, &member);

        Some(channel_permissions(base, channel, guild, &member))
    }
}

struct Channel {
    guild: Snowflake,
    value: Value,
}

#[derive(Default)]
pub struct ChannelAccess {
    memberships: Memberships,
    channels: HashMap<Snowflake, Channel>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Access {
    pub guild: Snowflake,
    pub permissions: u64,
    pub thread: bool,
}

impl Access {
    pub fn may_send(self) -> bool {
        let needed = if self.thread {
            SEND_MESSAGES_IN_THREADS
        } else {
            SEND_MESSAGES
        };

        self.permissions & needed != 0
    }
}

fn thread_parent(channel: &Value) -> Option<Snowflake> {
    let kind = channel.get("type").and_then(Value::as_u64)?;

    THREAD_TYPES
        .contains(&kind)
        .then(|| Snowflake::field(channel, "parent_id"))?
}

impl ChannelAccess {
    pub fn wants(name: &str) -> bool {
        CHANNEL_DISPATCHES.contains(&name) || MEMBERSHIP_DISPATCHES.contains(&name)
    }

    pub fn observe(&mut self, own: Snowflake, name: &str, data: &Value) {
        match name {
            "READY" => {
                self.memberships.clear();
                self.channels.clear();

                let merged = data.get("merged_members").and_then(Value::as_array);
                let guilds = data.get("guilds").and_then(Value::as_array);

                for (index, guild) in guilds.into_iter().flatten().enumerate() {
                    self.learn_server(own, guild, merged.and_then(|list| list.get(index)));
                }
            }

            "GUILD_CREATE" => self.learn_server(own, data, None),
            "CHANNEL_CREATE" | "CHANNEL_UPDATE" | "THREAD_CREATE" => self.learn_channel(data, None),

            "CHANNEL_DELETE" => {
                if let Some(id) = Snowflake::field(data, "id") {
                    self.channels.remove(&id);
                }
            }

            name => self.memberships.change(own, name, data),
        }
    }

    pub fn in_channel(&self, own: Snowflake, channel: Snowflake) -> Option<Access> {
        let known = self.channels.get(&channel)?;
        let (overwritten, thread) = match thread_parent(&known.value) {
            Some(parent) => (&self.channels.get(&parent)?.value, true),
            None => (&known.value, false),
        };

        self.memberships
            .in_channel(own, known.guild, overwritten)
            .map(|permissions| Access {
                guild: known.guild,
                permissions,
                thread,
            })
    }

    fn learn_server(&mut self, own: Snowflake, guild: &Value, merged: Option<&Value>) {
        self.memberships.learn_guild(own, guild, merged);

        let id = Snowflake::field(guild, "id");

        for pointer in ["/channels", "/threads", "/partial_updates/channels"] {
            let channels = guild.pointer(pointer).and_then(Value::as_array);

            for channel in channels.into_iter().flatten() {
                self.learn_channel(channel, id);
            }
        }
    }

    fn learn_channel(&mut self, channel: &Value, guild: Option<Snowflake>) {
        let guild = guild.or_else(|| Snowflake::field(channel, "guild_id"));

        if let (Some(id), Some(guild)) = (Snowflake::field(channel, "id"), guild) {
            self.channels.insert(
                id,
                Channel {
                    guild,
                    value: channel.clone(),
                },
            );
        }
    }
}
