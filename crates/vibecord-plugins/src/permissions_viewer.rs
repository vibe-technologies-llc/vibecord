use http::Method;
use serde_json::Value;
use vibecord_plugin_api::{
    CommandReply, Fetch, Fetched, HookContext, Invocation, MessageCommand, MessageInvocation,
    Plugin, PluginMeta, Snowflake,
};

const PERMISSIONS: &str = "Permissions";
const GUILD_TAG: &str = "guild";
const PROFILE_TAG: &str = "profile";
const CHANNEL_TAG: &str = "channel";
const PARENT_TAG: &str = "parent";
const THREAD_TYPES: &[u64] = &[10, 11, 12];
const ROLE_OVERWRITE: u64 = 0;
const MEMBER_OVERWRITE: u64 = 1;
const UNAVAILABLE: &str =
    "Discord no longer has this message (it was deleted, or fetching it failed).";

const PERMISSION_NAMES: &[(u32, &str)] = &[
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
const ADMINISTRATOR: u64 = 1 << 3;

static META: PluginMeta = PluginMeta {
    id: "permissions-viewer",
    name: "Permissions Viewer",
    description: "Adds Permissions to the Apps menu: the message author's roles, what they may do in the server, and what this channel adds or takes away.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[MessageCommand {
        name: PERMISSIONS,
        description: "Shows the author's roles and permissions here.",
        icon: None,
    }],
    chat_commands: &[],
    settings: &[],
};

pub struct PermissionsViewer;

fn every_permission() -> u64 {
    PERMISSION_NAMES
        .iter()
        .fold(0, |all, (bit, _)| all | (1 << bit))
}

fn bits(object: &Value, key: &str) -> u64 {
    object
        .get(key)
        .and_then(|value| match value {
            Value::String(text) => text.parse().ok(),
            other => other.as_u64(),
        })
        .unwrap_or(0)
}

fn names(permissions: u64) -> Vec<String> {
    (0..u64::BITS)
        .filter(|bit| permissions & (1 << bit) != 0)
        .map(|bit| {
            PERMISSION_NAMES
                .iter()
                .find(|(known, _)| *known == bit)
                .map_or_else(|| format!("bit {bit}"), |(_, name)| (*name).to_owned())
        })
        .collect()
}

fn listed(permissions: u64) -> String {
    let names = names(permissions);

    if names.is_empty() {
        "nothing".to_owned()
    } else {
        names.join(", ")
    }
}

fn fetched_json(fetched: &[Fetched], tag: &str) -> Option<Value> {
    Fetched::tagged(fetched, tag)?
        .response()
        .filter(|response| response.is_success())?
        .json()
}

struct Member {
    id: Snowflake,
    roles: Vec<Snowflake>,
}

fn server_permissions(guild: &Value, guild_id: Snowflake, member: &Member) -> u64 {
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

fn channel_permissions(base: u64, channel: &Value, guild_id: Snowflake, member: &Member) -> u64 {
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

fn describe(
    guild: &Value,
    guild_id: Snowflake,
    channel: Option<&Value>,
    member: &Member,
) -> String {
    let server = server_permissions(guild, guild_id, member);
    let owner = Snowflake::field(guild, "owner_id") == Some(member.id);

    let roles = if member.roles.is_empty() {
        "none besides @everyone".to_owned()
    } else {
        member
            .roles
            .iter()
            .map(|role| format!("<@&{role}>"))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let server_line = if owner {
        "owns the server, so every permission".to_owned()
    } else if server == every_permission() {
        "Administrator, so every permission".to_owned()
    } else {
        listed(server)
    };

    let mut lines = vec![
        format!("**Permissions of <@{}>**", member.id),
        format!("**Roles:** {roles}"),
        format!("**Server:** {server_line}"),
    ];

    match channel {
        Some(channel) => {
            let here = channel_permissions(server, channel, guild_id, member);
            let added = here & !server;
            let removed = server & !here;

            lines.push(match (added, removed) {
                (0, 0) => "**This channel:** the same as the server".to_owned(),
                (added, 0) => format!("**This channel adds:** {}", listed(added)),
                (0, removed) => format!("**This channel takes away:** {}", listed(removed)),
                (added, removed) => format!(
                    "**This channel adds:** {}\n**This channel takes away:** {}",
                    listed(added),
                    listed(removed)
                ),
            });
        }
        None => lines.push("-# Discord did not send this channel's overwrites.".to_owned()),
    }

    lines.join("\n")
}

fn rounds(invocation: &MessageInvocation<'_>, author: Snowflake, guild: Snowflake) -> Vec<Fetch> {
    vec![
        Fetch::discord(Method::GET, format!("/guilds/{guild}")).tagged(GUILD_TAG),
        Fetch::discord(
            Method::GET,
            format!("/users/{author}/profile?guild_id={guild}"),
        )
        .tagged(PROFILE_TAG),
        Fetch::discord(Method::GET, format!("/channels/{}", invocation.channel_id))
            .tagged(CHANNEL_TAG),
    ]
}

fn author_of(invocation: &MessageInvocation<'_>) -> Option<Snowflake> {
    invocation
        .message?
        .get("author")
        .and_then(|author| Snowflake::field(author, "id"))
}

impl Plugin for PermissionsViewer {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn on_message_command(
        &mut self,
        _context: HookContext<'_>,
        invocation: &MessageInvocation<'_>,
    ) -> CommandReply {
        let Some(guild) = invocation.guild_id else {
            return CommandReply::text("Permissions only exist in a server.");
        };
        let Some(author) = author_of(invocation) else {
            return CommandReply::text(UNAVAILABLE);
        };

        CommandReply::fetching(rounds(invocation, author, guild))
    }

    fn on_fetched(
        &mut self,
        _context: HookContext<'_>,
        invocation: Invocation<'_>,
        fetched: &[Fetched],
    ) -> CommandReply {
        let Invocation::Message(invocation) = invocation else {
            return CommandReply::text(UNAVAILABLE);
        };
        let (Some(guild_id), Some(author)) = (invocation.guild_id, author_of(&invocation)) else {
            return CommandReply::text(UNAVAILABLE);
        };
        let Some(guild) = fetched_json(fetched, GUILD_TAG) else {
            return CommandReply::text("Discord did not send this server's roles.");
        };

        let channel = fetched_json(fetched, CHANNEL_TAG);
        let parent = channel
            .as_ref()
            .filter(|channel| {
                channel
                    .get("type")
                    .and_then(Value::as_u64)
                    .is_some_and(|kind| THREAD_TYPES.contains(&kind))
            })
            .and_then(|thread| Snowflake::field(thread, "parent_id"));

        if let Some(parent) = parent
            && Fetched::tagged(fetched, PARENT_TAG).is_none()
        {
            let mut again = rounds(&invocation, author, guild_id);

            again.push(
                Fetch::discord(Method::GET, format!("/channels/{parent}")).tagged(PARENT_TAG),
            );

            return CommandReply::fetching(again);
        }

        let roles = fetched_json(fetched, PROFILE_TAG)
            .and_then(|profile| {
                profile
                    .get("guild_member")?
                    .get("roles")?
                    .as_array()
                    .cloned()
            })
            .unwrap_or_default()
            .iter()
            .filter_map(Snowflake::from_json)
            .collect();
        let member = Member { id: author, roles };
        let overwrites_from = fetched_json(fetched, PARENT_TAG).or(channel);

        CommandReply::text(describe(
            &guild,
            guild_id,
            overwrites_from.as_ref(),
            &member,
        ))
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use vibecord_plugin_api::{FetchResponse, FetchTarget, Session};

    use super::*;
    use crate::testing::context;

    const SEND: u64 = 1 << 11;
    const VIEW: u64 = 1 << 10;
    const KICK: u64 = 1 << 1;
    const MANAGE_MESSAGES: u64 = 1 << 13;

    fn guild(owner: &str) -> Value {
        json!({
            "id": "1",
            "owner_id": owner,
            "roles": [
                { "id": "1", "permissions": (VIEW | SEND).to_string() },
                { "id": "2", "permissions": KICK.to_string() },
                { "id": "3", "permissions": ADMINISTRATOR.to_string() },
            ],
        })
    }

    fn message() -> Value {
        json!({ "id": "9", "author": { "id": "7" }, "content": "hi" })
    }

    fn invocation(message: &Value) -> MessageInvocation<'_> {
        MessageInvocation {
            command: PERMISSIONS,
            message_id: Snowflake(9),
            channel_id: Snowflake(50),
            guild_id: Some(Snowflake(1)),
            message: Some(message),
        }
    }

    fn answer(fetch: &Fetch, body: Value) -> Fetched {
        Fetched {
            fetch: fetch.clone(),
            result: Ok(FetchResponse {
                status: 200,
                content_type: Some("application/json".into()),
                body: body.to_string().into_bytes(),
            }),
        }
    }

    fn requested(reply: CommandReply) -> Vec<Fetch> {
        reply.fetches
    }

    fn profile(roles: &[&str]) -> Value {
        json!({ "guild_member": { "roles": roles } })
    }

    fn reply_text(reply: &CommandReply) -> &str {
        reply.content.as_str()
    }

    #[test]
    fn roles_and_overwrites_decide_what_the_author_may_do() {
        let session = Session::default();
        let message = message();
        let mut plugin = PermissionsViewer;

        let fetches =
            requested(plugin.on_message_command(context(&session), &invocation(&message)));

        assert_eq!(
            fetches
                .iter()
                .map(|fetch| fetch.target.clone())
                .collect::<Vec<_>>(),
            vec![
                FetchTarget::Discord {
                    route: "/guilds/1".into()
                },
                FetchTarget::Discord {
                    route: "/users/7/profile?guild_id=1".into()
                },
                FetchTarget::Discord {
                    route: "/channels/50".into()
                },
            ]
        );

        let channel = json!({
            "id": "50",
            "type": 0,
            "permission_overwrites": [
                { "id": "1", "type": 0, "allow": "0", "deny": SEND.to_string() },
                { "id": "2", "type": 0, "allow": MANAGE_MESSAGES.to_string(), "deny": "0" },
                { "id": "7", "type": 1, "allow": SEND.to_string(), "deny": KICK.to_string() },
            ],
        });
        let fetched = [
            answer(&fetches[0], guild("100")),
            answer(&fetches[1], profile(&["2"])),
            answer(&fetches[2], channel),
        ];

        let reply = plugin.on_fetched(
            context(&session),
            Invocation::Message(invocation(&message)),
            &fetched,
        );

        assert_eq!(
            reply_text(&reply),
            "**Permissions of <@7>**\n**Roles:** <@&2>\n**Server:** Kick Members, View Channels, Send Messages\n**This channel adds:** Manage Messages\n**This channel takes away:** Kick Members"
        );
    }

    #[test]
    fn administrators_and_owners_have_everything() {
        let member = Member {
            id: Snowflake(7),
            roles: vec![Snowflake(3)],
        };
        let denied = json!({ "permission_overwrites": [{ "id": "7", "type": 1, "allow": "0", "deny": VIEW.to_string() }] });

        assert_eq!(
            server_permissions(&guild("100"), Snowflake(1), &member),
            every_permission()
        );
        assert_eq!(
            channel_permissions(every_permission(), &denied, Snowflake(1), &member),
            every_permission()
        );
        assert!(
            describe(
                &guild("7"),
                Snowflake(1),
                Some(&denied),
                &Member {
                    id: Snowflake(7),
                    roles: Vec::new()
                }
            )
            .contains("owns the server, so every permission")
        );
        assert_eq!(names(1 << 60), vec!["bit 60".to_owned()]);
    }

    #[test]
    fn threads_take_their_parent_channels_overwrites() {
        let session = Session::default();
        let message = message();
        let mut plugin = PermissionsViewer;

        let first = requested(plugin.on_message_command(context(&session), &invocation(&message)));
        let thread = json!({ "id": "50", "type": 11, "parent_id": "40" });

        let fetched = [
            answer(&first[0], guild("100")),
            answer(&first[1], profile(&[])),
            answer(&first[2], thread.clone()),
        ];

        let second = requested(plugin.on_fetched(
            context(&session),
            Invocation::Message(invocation(&message)),
            &fetched,
        ));

        assert_eq!(
            second[3].target,
            FetchTarget::Discord {
                route: "/channels/40".into()
            }
        );

        let parent = json!({ "id": "40", "permission_overwrites": [{ "id": "1", "type": 0, "allow": "0", "deny": SEND.to_string() }] });
        let fetched = [
            answer(&second[0], guild("100")),
            answer(&second[1], profile(&[])),
            answer(&second[2], thread),
            answer(&second[3], parent),
        ];

        let reply = plugin.on_fetched(
            context(&session),
            Invocation::Message(invocation(&message)),
            &fetched,
        );

        assert!(reply_text(&reply).ends_with("**This channel takes away:** Send Messages"));
        assert!(reply_text(&reply).contains("**Roles:** none besides @everyone"));
    }
}
