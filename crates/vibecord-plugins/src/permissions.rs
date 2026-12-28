use serde_json::Value;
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
