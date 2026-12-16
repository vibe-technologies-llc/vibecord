use http::Method;
use serde_json::{Value, json};
use vibecord_plugin_api::{
    ChatCommand, ChatInvocation, CommandReply, Fetch, Fetched, HookContext, Invocation, Plugin,
    PluginMeta,
};

const PAUSE: &str = "pause-invites";
const RESUME: &str = "resume-invites";
const GUILD_TAG: &str = "guild";
const PATCH_TAG: &str = "features";
const INVITES_DISABLED: &str = "INVITES_DISABLED";

static META: PluginMeta = PluginMeta {
    id: "pause-invites-forever",
    name: "Pause Invites Forever",
    description: "Adds /pause-invites, which pauses a server's invites with no end date instead of Discord's 24 hours, and /resume-invites. Needs the Manage Server permission.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[],
    chat_commands: &[
        ChatCommand {
            name: PAUSE,
            description: "Pause this server's invites until you resume them",
            options: &[],
        },
        ChatCommand {
            name: RESUME,
            description: "Let people join this server by invite again",
            options: &[],
        },
    ],
    settings: &[],
};

pub struct PauseInvitesForever;

fn response_json(fetched: &[Fetched], tag: &str) -> Option<Result<Value, String>> {
    let result = &Fetched::tagged(fetched, tag)?.result;

    Some(match result {
        Ok(response) if response.is_success() => Ok(response.json().unwrap_or(Value::Null)),
        Ok(response) => Err(format!("Discord refused (HTTP {}).", response.status)),
        Err(error) => Err(format!("Asking Discord failed: {error}.")),
    })
}

impl Plugin for PauseInvitesForever {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn on_chat_command(
        &mut self,
        _context: HookContext<'_>,
        invocation: &ChatInvocation<'_>,
    ) -> CommandReply {
        let Some(guild) = invocation.guild_id else {
            return CommandReply::text("Run this in a server's channel.");
        };

        CommandReply::fetching(vec![
            Fetch::discord(Method::GET, format!("/guilds/{guild}")).tagged(GUILD_TAG),
        ])
    }

    fn on_fetched(
        &mut self,
        _context: HookContext<'_>,
        invocation: Invocation<'_>,
        fetched: &[Fetched],
    ) -> CommandReply {
        let pause = invocation.command() == PAUSE;

        if let Some(patched) = response_json(fetched, PATCH_TAG) {
            return CommandReply::text(match (patched, pause) {
                (Ok(_), true) => {
                    "Invites to this server are paused until you run /resume-invites.".to_owned()
                }

                (Ok(_), false) => "Invites to this server work again.".to_owned(),
                (Err(reason), _) => reason,
            });
        }

        let guild = match response_json(fetched, GUILD_TAG) {
            Some(Ok(guild)) => guild,
            Some(Err(reason)) => return CommandReply::text(reason),
            None => return CommandReply::text("The server was never fetched."),
        };

        let Some(id) = guild.get("id").and_then(Value::as_str) else {
            return CommandReply::text("Discord answered without the server.");
        };

        let mut features: Vec<String> = guild
            .get("features")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect();

        let paused = features.iter().any(|feature| feature == INVITES_DISABLED);

        match (pause, paused) {
            (true, true) => {
                return CommandReply::text("Invites to this server are already paused.");
            }

            (false, false) => return CommandReply::text("Invites to this server are not paused."),
            (true, false) => features.push(INVITES_DISABLED.to_owned()),
            (false, true) => features.retain(|feature| feature != INVITES_DISABLED),
        }

        CommandReply::fetching(vec![
            Fetch::discord(Method::PATCH, format!("/guilds/{id}"))
                .json(json!({ "features": features }))
                .tagged(PATCH_TAG),
        ])
    }
}

#[cfg(test)]
mod tests {
    use vibecord_plugin_api::{FetchResponse, FetchTarget, Session, Snowflake};

    use super::*;
    use crate::testing::context;

    fn invocation(command: &str) -> ChatInvocation<'_> {
        ChatInvocation {
            command,
            channel_id: Snowflake(2),
            guild_id: Some(Snowflake(60)),
            options: &[],
        }
    }

    fn answered(tag: &str, status: u16, body: Value) -> Fetched {
        Fetched {
            fetch: Fetch::discord(Method::GET, "/guilds/60").tagged(tag),
            result: Ok(FetchResponse {
                status,
                content_type: Some("application/json".into()),
                body: serde_json::to_vec(&body).unwrap(),
            }),
        }
    }

    fn resume(command: &str, fetched: Fetched) -> CommandReply {
        let session = Session::default();

        PauseInvitesForever.on_fetched(
            context(&session),
            Invocation::Chat(invocation(command)),
            &[fetched],
        )
    }

    #[test]
    fn pausing_adds_the_feature_and_resuming_removes_it() {
        let session = Session::default();

        assert_eq!(
            PauseInvitesForever
                .on_chat_command(context(&session), &invocation(PAUSE))
                .fetches[0]
                .target,
            FetchTarget::Discord {
                route: "/guilds/60".into()
            }
        );

        let paused = resume(
            PAUSE,
            answered(
                GUILD_TAG,
                200,
                json!({ "id": "60", "features": ["COMMUNITY"] }),
            ),
        );

        assert_eq!(paused.fetches[0].method, Method::PATCH);
        assert_eq!(
            paused.fetches[0].body,
            Some(json!({ "features": ["COMMUNITY", "INVITES_DISABLED"] }))
        );

        let resumed = resume(
            RESUME,
            answered(
                GUILD_TAG,
                200,
                json!({ "id": "60", "features": ["INVITES_DISABLED", "COMMUNITY"] }),
            ),
        );

        assert_eq!(
            resumed.fetches[0].body,
            Some(json!({ "features": ["COMMUNITY"] }))
        );
    }

    #[test]
    fn outcomes_are_reported() {
        assert_eq!(
            resume(PAUSE, answered(PATCH_TAG, 200, json!({}))).content,
            "Invites to this server are paused until you run /resume-invites."
        );
        assert_eq!(
            resume(PAUSE, answered(PATCH_TAG, 403, json!({}))).content,
            "Discord refused (HTTP 403)."
        );
        assert_eq!(
            resume(
                RESUME,
                answered(GUILD_TAG, 200, json!({ "id": "60", "features": [] }))
            )
            .content,
            "Invites to this server are not paused."
        );
    }
}
