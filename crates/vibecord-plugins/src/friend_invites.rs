use http::Method;
use serde_json::{Value, json};
use vibecord_plugin_api::{
    ChatCommand, ChatInvocation, CommandReply, Fetch, FetchError, FetchResponse, Fetched,
    HookContext, Invocation, Plugin, PluginMeta, Timestamp, TimestampStyle,
};
use vibecord_surface::Surface;

const CREATE: &str = "create-friend-invite";
const VIEW: &str = "view-friend-invites";
const REVOKE: &str = "revoke-friend-invites";
const INVITES_ROUTE: &str = "/users/@me/invites";
const INVITES_TAG: &str = "invites";

static META: PluginMeta = PluginMeta {
    id: "friend-invites",
    name: "Friend Invites",
    description: "Adds /create-friend-invite, /view-friend-invites and /revoke-friend-invites: links that make whoever opens them your friend.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[],
    chat_commands: &[
        ChatCommand {
            name: CREATE,
            description: "Create a link that adds you as a friend",
            options: &[],
        },
        ChatCommand {
            name: VIEW,
            description: "List your friend invites",
            options: &[],
        },
        ChatCommand {
            name: REVOKE,
            description: "Revoke all your friend invites",
            options: &[],
        },
    ],
    settings: &[],
};

pub struct FriendInvites {
    invite_base: String,
}

impl FriendInvites {
    pub fn new(surface: &Surface) -> Self {
        Self {
            invite_base: format!("https://{}/invite", surface.links.canonical),
        }
    }

    fn describe(&self, invite: &Value) -> Option<String> {
        let code = invite.get("code")?.as_str()?;
        let mut parts = vec![format!("{}/{code}", self.invite_base)];

        if let Some(expires) = invite
            .get("expires_at")
            .and_then(Value::as_str)
            .and_then(Timestamp::parse_iso8601)
        {
            parts.push(format!(
                "expires {}",
                expires.markdown(TimestampStyle::Relative)
            ));
        }

        let uses = invite.get("uses").and_then(Value::as_u64);
        let max_uses = invite
            .get("max_uses")
            .and_then(Value::as_u64)
            .filter(|max| *max > 0);

        match (uses, max_uses) {
            (Some(uses), Some(max)) => parts.push(format!("used {uses} of {max} times")),
            (None, Some(max)) => parts.push(format!("{max} uses")),
            _ => {}
        }

        Some(parts.join(" · "))
    }
}

fn failure(action: &str, result: &Result<FetchResponse, FetchError>) -> String {
    match result {
        Ok(response) => format!("Discord refused to {action} (HTTP {}).", response.status),
        Err(error) => format!("Asking Discord to {action} failed: {error}."),
    }
}

impl Plugin for FriendInvites {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn on_chat_command(
        &mut self,
        _context: HookContext<'_>,
        invocation: &ChatInvocation<'_>,
    ) -> CommandReply {
        let fetch = match invocation.command {
            CREATE => Fetch::discord(Method::POST, INVITES_ROUTE).json(json!({})),
            VIEW => Fetch::discord(Method::GET, INVITES_ROUTE),
            REVOKE => Fetch::discord(Method::DELETE, INVITES_ROUTE),
            _ => return CommandReply::default(),
        };

        CommandReply::fetching(vec![fetch.tagged(INVITES_TAG)])
    }

    fn on_fetched(
        &mut self,
        _context: HookContext<'_>,
        invocation: Invocation<'_>,
        fetched: &[Fetched],
    ) -> CommandReply {
        let Some(result) = Fetched::tagged(fetched, INVITES_TAG).map(|fetched| &fetched.result)
        else {
            return CommandReply::text("The invite request was never sent.");
        };

        let action = match invocation.command() {
            CREATE => "create a friend invite",
            VIEW => "list your friend invites",
            _ => "revoke your friend invites",
        };

        let Some(response) = result
            .as_ref()
            .ok()
            .filter(|response| response.is_success())
        else {
            return CommandReply::text(failure(action, result));
        };

        let answer = response.json();

        let content = match invocation.command() {
            CREATE => answer
                .as_ref()
                .and_then(|invite| self.describe(invite))
                .map_or_else(
                    || "Discord created an invite but sent no code back.".to_owned(),
                    |line| format!("Your new friend invite:\n{line}"),
                ),

            VIEW => {
                let lines: Vec<String> = answer
                    .as_ref()
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(|invite| self.describe(invite))
                    .collect();

                if lines.is_empty() {
                    "You have no friend invites.".to_owned()
                } else {
                    lines.join("\n")
                }
            }

            _ => "Revoked all your friend invites.".to_owned(),
        };

        CommandReply::text(content)
    }
}

#[cfg(test)]
mod tests {
    use vibecord_plugin_api::{FetchTarget, Session, Snowflake};

    use super::*;
    use crate::testing::context;

    fn invocation(command: &str) -> ChatInvocation<'_> {
        ChatInvocation {
            command,
            channel_id: Snowflake(1),
            guild_id: None,
            options: &[],
        }
    }

    fn answered(status: u16, body: Value) -> Fetched {
        Fetched {
            fetch: Fetch::discord(Method::GET, INVITES_ROUTE).tagged(INVITES_TAG),
            result: Ok(FetchResponse {
                status,
                content_type: Some("application/json".into()),
                body: serde_json::to_vec(&body).unwrap(),
            }),
        }
    }

    fn answer(command: &str, fetched: Fetched) -> String {
        let session = Session::default();

        FriendInvites::new(&Surface::default())
            .on_fetched(
                context(&session),
                Invocation::Chat(invocation(command)),
                &[fetched],
            )
            .content
    }

    #[test]
    fn each_command_asks_the_invites_route() {
        let session = Session::default();
        let mut plugin = FriendInvites::new(&Surface::default());

        for (command, method) in [
            (CREATE, Method::POST),
            (VIEW, Method::GET),
            (REVOKE, Method::DELETE),
        ] {
            let reply = plugin.on_chat_command(context(&session), &invocation(command));

            assert_eq!(reply.fetches[0].method, method);
            assert_eq!(
                reply.fetches[0].target,
                FetchTarget::Discord {
                    route: INVITES_ROUTE.into()
                }
            );
        }
    }

    #[test]
    fn invites_are_shown_as_links() {
        let invite = json!({
            "code": "abc",
            "expires_at": "2025-12-10T21:33:20+00:00",
            "uses": 1,
            "max_uses": 5,
        });

        assert_eq!(
            answer(CREATE, answered(200, invite.clone())),
            "Your new friend invite:\nhttps://discord.com/invite/abc · expires <t:1765402400:R> · used 1 of 5 times"
        );
        assert_eq!(
            answer(VIEW, answered(200, json!([invite, { "code": "def" }]))),
            "https://discord.com/invite/abc · expires <t:1765402400:R> · used 1 of 5 times\nhttps://discord.com/invite/def"
        );
        assert_eq!(
            answer(VIEW, answered(200, json!([]))),
            "You have no friend invites."
        );
        assert_eq!(
            answer(REVOKE, answered(200, json!([]))),
            "Revoked all your friend invites."
        );
    }

    #[test]
    fn refusals_say_what_failed() {
        assert_eq!(
            answer(CREATE, answered(403, json!({}))),
            "Discord refused to create a friend invite (HTTP 403)."
        );
    }
}
