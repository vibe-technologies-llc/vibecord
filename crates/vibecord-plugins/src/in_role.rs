use http::Method;
use serde_json::Value;
use vibecord_plugin_api::{
    ChatCommand, ChatInvocation, ChatOption, ChatOptionKind, CommandReply, Fetch, Fetched,
    HookContext, Invocation, Plugin, PluginMeta, Snowflake,
};

const IN_ROLE: &str = "in-role";
const ROLE: &str = "role";
const ROLES_TAG: &str = "roles";
const MEMBERS_TAG: &str = "members";
const COUNTS_TAG: &str = "counts";
const MAX_MENTIONS: usize = 100;

static META: PluginMeta = PluginMeta {
    id: "in-role",
    name: "In Role",
    description: "Adds /in-role, which lists the members of a server role, without pinging them. Discord may only answer people who can manage roles.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[],
    chat_commands: &[ChatCommand {
        name: IN_ROLE,
        description: "List the members of a role",
        options: &[ChatOption {
            name: ROLE,
            description: "The role's mention, id or name",
            kind: ChatOptionKind::Text,
            required: true,
        }],
    }],
    settings: &[],
};

pub struct InRole;

fn role_id(text: &str) -> Option<Snowflake> {
    let inner = text
        .strip_prefix("<@&")
        .and_then(|rest| rest.strip_suffix('>'))
        .unwrap_or(text);

    inner
        .bytes()
        .all(|byte| byte.is_ascii_digit())
        .then(|| inner.parse().ok())?
}

fn named(roles: &Value, name: &str) -> Vec<Snowflake> {
    let wanted = name.trim_start_matches('@').to_lowercase();

    roles
        .as_array()
        .into_iter()
        .flatten()
        .filter(|role| {
            role.get("name")
                .and_then(Value::as_str)
                .is_some_and(|name| name.trim_start_matches('@').to_lowercase() == wanted)
        })
        .filter_map(|role| Snowflake::field(role, "id"))
        .collect()
}

fn members_of(guild: Snowflake, role: Snowflake) -> CommandReply {
    if role == guild {
        return CommandReply::text("Everyone is in @everyone; pick another role.");
    }

    CommandReply::fetching(vec![
        Fetch::discord(
            Method::GET,
            format!("/guilds/{guild}/roles/{role}/member-ids"),
        )
        .tagged(format!("{MEMBERS_TAG}:{role}")),
        Fetch::discord(Method::GET, format!("/guilds/{guild}/roles/member-counts"))
            .tagged(COUNTS_TAG),
    ])
}

fn describe(role: Snowflake, members: &[Snowflake], counted: Option<u64>) -> String {
    let shown = members.len().min(MAX_MENTIONS);

    if shown == 0 {
        return format!("Nobody has <@&{role}>.");
    }

    let total = counted.map_or_else(
        || {
            if members.len() >= MAX_MENTIONS {
                format!("at least {}", members.len())
            } else {
                members.len().to_string()
            }
        },
        |count| count.max(members.len() as u64).to_string(),
    );
    let mentions = members[..shown]
        .iter()
        .map(|member| format!("<@{member}>"))
        .collect::<Vec<_>>()
        .join(" ");

    format!("**<@&{role}>** · {total} members, showing {shown}\n{mentions}")
}

impl Plugin for InRole {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn on_chat_command(
        &mut self,
        _context: HookContext<'_>,
        invocation: &ChatInvocation<'_>,
    ) -> CommandReply {
        let Some(guild) = invocation.guild_id else {
            return CommandReply::text("Run /in-role in a server's channel.");
        };
        let wanted = invocation.text(ROLE).unwrap_or_default().trim();

        if wanted.is_empty() {
            return CommandReply::text("Name a role.");
        }

        match role_id(wanted) {
            Some(role) => members_of(guild, role),
            None => CommandReply::fetching(vec![
                Fetch::discord(Method::GET, format!("/guilds/{guild}/roles")).tagged(ROLES_TAG),
            ]),
        }
    }

    fn on_fetched(
        &mut self,
        _context: HookContext<'_>,
        invocation: Invocation<'_>,
        fetched: &[Fetched],
    ) -> CommandReply {
        let Invocation::Chat(invocation) = invocation else {
            return CommandReply::text("Run /in-role in a server's channel.");
        };
        let Some(guild) = invocation.guild_id else {
            return CommandReply::text("Run /in-role in a server's channel.");
        };

        if let Some(answer) = Fetched::tagged(fetched, ROLES_TAG) {
            let Some(roles) = answer.success_json() else {
                return CommandReply::text("Discord did not send this server's roles.");
            };
            let wanted = invocation.text(ROLE).unwrap_or_default().trim();

            return match named(&roles, wanted)[..] {
                [role] => members_of(guild, role),
                [] => CommandReply::text("This server has no role of that name."),
                _ => CommandReply::text(
                    "Several roles have that name; give the role's mention or id.",
                ),
            };
        }

        let members = fetched.iter().find_map(|answer| {
            let role: Snowflake = answer
                .fetch
                .tag
                .strip_prefix(MEMBERS_TAG)?
                .strip_prefix(':')?
                .parse()
                .ok()?;

            Some((role, answer.success_json()?))
        });
        let Some((role, Value::Array(ids))) = members else {
            return CommandReply::text(
                "Discord did not let you list that role's members (it may need Manage Roles).",
            );
        };
        let ids: Vec<Snowflake> = ids.iter().filter_map(Snowflake::from_json).collect();
        let counted = Fetched::tagged(fetched, COUNTS_TAG)
            .and_then(Fetched::success_json)
            .and_then(|counts| counts.get(role.to_string())?.as_u64());

        CommandReply::text(describe(role, &ids, counted))
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use vibecord_plugin_api::{FetchResponse, FetchTarget, Session};

    use super::*;
    use crate::testing::context;

    fn invocation(options: &[(String, Value)]) -> ChatInvocation<'_> {
        ChatInvocation {
            command: IN_ROLE,
            channel_id: Snowflake(2),
            guild_id: Some(Snowflake(1)),
            options,
        }
    }

    fn options(role: &str) -> Vec<(String, Value)> {
        vec![(ROLE.to_owned(), json!(role))]
    }

    fn asked(role: &str) -> CommandReply {
        let session = Session::default();

        InRole.on_chat_command(context(&session), &invocation(&options(role)))
    }

    fn answered(role: &str, answers: &[(&str, u16, Value)]) -> CommandReply {
        let session = Session::default();
        let options = options(role);
        let fetched: Vec<Fetched> = answers
            .iter()
            .map(|(tag, status, body)| Fetched {
                fetch: Fetch::discord(Method::GET, "/x").tagged(*tag),
                result: Ok(FetchResponse {
                    status: *status,
                    content_type: None,
                    body: body.to_string().into_bytes(),
                }),
            })
            .collect();

        InRole.on_fetched(
            context(&session),
            Invocation::Chat(invocation(&options)),
            &fetched,
        )
    }

    fn routes(reply: &CommandReply) -> Vec<FetchTarget> {
        reply
            .fetches
            .iter()
            .map(|fetch| fetch.target.clone())
            .collect()
    }

    #[test]
    fn mentions_and_ids_go_straight_to_the_members() {
        for role in ["<@&5>", "5"] {
            assert_eq!(
                routes(&asked(role))[0],
                FetchTarget::Discord {
                    route: "/guilds/1/roles/5/member-ids".into()
                }
            );
        }

        assert!(asked("1").fetches.is_empty());
    }

    #[test]
    fn a_name_is_matched_on_the_servers_roles() {
        assert_eq!(
            routes(&asked("@Mods")),
            vec![FetchTarget::Discord {
                route: "/guilds/1/roles".into()
            }]
        );

        let roles = json!([{ "id": "5", "name": "mods" }, { "id": "6", "name": "other" }]);
        let reply = answered("@Mods", &[(ROLES_TAG, 200, roles.clone())]);

        assert_eq!(reply.fetches[0].tag, "members:5");
        assert_eq!(
            answered("nobody", &[(ROLES_TAG, 200, roles)]).content,
            "This server has no role of that name."
        );
    }

    #[test]
    fn members_are_mentioned_with_the_total() {
        let ids: Vec<Value> = (100..200).map(|id| json!(id.to_string())).collect();
        let many = answered(
            "5",
            &[
                ("members:5", 200, Value::Array(ids)),
                (COUNTS_TAG, 200, json!({ "5": 250 })),
            ],
        );
        let few = answered("5", &[("members:5", 200, json!(["100", "101"]))]);

        assert!(
            many.content
                .starts_with("**<@&5>** · 250 members, showing 100\n<@100> ")
        );
        assert_eq!(
            few.content,
            "**<@&5>** · 2 members, showing 2\n<@100> <@101>"
        );
    }

    #[test]
    fn refusals_and_empty_roles_say_so() {
        assert!(
            answered("5", &[("members:5", 403, json!({}))])
                .content
                .contains("Manage Roles")
        );
        assert_eq!(
            answered("5", &[("members:5", 200, json!([]))]).content,
            "Nobody has <@&5>."
        );
    }
}
