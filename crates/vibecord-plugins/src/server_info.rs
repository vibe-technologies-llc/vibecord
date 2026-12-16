use http::Method;
use serde_json::Value;
use vibecord_plugin_api::{
    ChatCommand, ChatInvocation, CommandReply, Fetch, Fetched, HookContext, Invocation, Plugin,
    PluginMeta, Snowflake, TimestampStyle,
};

const SERVER_INFO: &str = "server-info";
const GUILD_TAG: &str = "guild";
const VERIFICATION_LEVELS: &[&str] = &["None", "Low", "Medium", "High", "Highest"];
const CONTENT_FILTERS: &[&str] = &["Off", "Members without roles", "All members"];
const MAX_FEATURES: usize = 40;

static META: PluginMeta = PluginMeta {
    id: "server-info",
    name: "Server Info",
    description: "Adds /server-info: the server's owner, age, members, boosts, safety levels and features.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[],
    chat_commands: &[ChatCommand {
        name: SERVER_INFO,
        description: "Show details about this server",
        options: &[],
    }],
    settings: &[],
};

fn count(guild: &Value, key: &str) -> Option<u64> {
    guild.get(key).and_then(Value::as_u64)
}

fn listed(guild: &Value, key: &str) -> usize {
    guild.get(key).and_then(Value::as_array).map_or(0, Vec::len)
}

fn feature_name(feature: &str) -> String {
    let words: Vec<String> = feature
        .split('_')
        .filter(|word| !word.is_empty())
        .map(|word| {
            let lower = word.to_lowercase();
            let mut letters = lower.chars();

            letters.next().map_or_else(String::new, |first| {
                first.to_uppercase().chain(letters).collect()
            })
        })
        .collect();

    words.join(" ")
}

fn describe(guild: &Value) -> Option<String> {
    let id = Snowflake::field(guild, "id")?;
    let name = guild
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("This server");

    let mut lines = vec![format!("## {name}")];

    if let Some(description) = guild
        .get("description")
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
    {
        lines.push(format!("-# {description}"));
    }

    if let Some(owner) = Snowflake::field(guild, "owner_id") {
        lines.push(format!("**Owner:** <@{owner}>"));
    }

    lines.push(format!(
        "**Created:** {} ({})",
        id.created_at().markdown(TimestampStyle::ShortDateTime),
        id.created_at().markdown(TimestampStyle::Relative)
    ));

    match (
        count(guild, "approximate_member_count"),
        count(guild, "approximate_presence_count"),
    ) {
        (Some(members), Some(online)) => {
            lines.push(format!("**Members:** {members}, {online} online"));
        }

        (Some(members), None) => lines.push(format!("**Members:** {members}")),
        _ => {}
    }

    let boosts = count(guild, "premium_subscription_count").unwrap_or(0);
    let tier = count(guild, "premium_tier").unwrap_or(0);

    lines.push(format!("**Boosts:** {boosts} (level {tier})"));

    if let Some(level) = count(guild, "verification_level")
        .and_then(|level| usize::try_from(level).ok())
        .and_then(|level| VERIFICATION_LEVELS.get(level))
    {
        lines.push(format!("**Verification:** {level}"));
    }

    if let Some(filter) = count(guild, "explicit_content_filter")
        .and_then(|filter| usize::try_from(filter).ok())
        .and_then(|filter| CONTENT_FILTERS.get(filter))
    {
        lines.push(format!("**Explicit media filter:** {filter}"));
    }

    if guild.get("mfa_level").and_then(Value::as_u64) == Some(1) {
        lines.push("**Moderators need two-factor authentication**".to_owned());
    }

    lines.push(format!(
        "**Roles:** {} · **Emojis:** {} · **Stickers:** {}",
        listed(guild, "roles"),
        listed(guild, "emojis"),
        listed(guild, "stickers")
    ));

    if let Some(vanity) = guild
        .get("vanity_url_code")
        .and_then(Value::as_str)
        .filter(|code| !code.is_empty())
    {
        lines.push(format!("**Vanity invite:** `{vanity}`"));
    }

    if let Some(locale) = guild.get("preferred_locale").and_then(Value::as_str) {
        lines.push(format!("**Language:** {locale}"));
    }

    let mut features: Vec<String> = guild
        .get("features")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(feature_name)
        .collect();

    features.sort();

    if !features.is_empty() {
        let shown = features.len().min(MAX_FEATURES);
        let mut text = features[..shown].join(", ");

        if features.len() > shown {
            text.push_str(&format!(" and {} more", features.len() - shown));
        }

        lines.push(format!("**Features:** {text}"));
    }

    Some(lines.join("\n"))
}

pub struct ServerInfo;

impl Plugin for ServerInfo {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn on_chat_command(
        &mut self,
        _context: HookContext<'_>,
        invocation: &ChatInvocation<'_>,
    ) -> CommandReply {
        let Some(guild) = invocation.guild_id else {
            return CommandReply::text("Run /server-info in a server's channel.");
        };

        CommandReply::fetching(vec![
            Fetch::discord(Method::GET, format!("/guilds/{guild}?with_counts=true"))
                .tagged(GUILD_TAG),
        ])
    }

    fn on_fetched(
        &mut self,
        _context: HookContext<'_>,
        _invocation: Invocation<'_>,
        fetched: &[Fetched],
    ) -> CommandReply {
        let guild = Fetched::tagged(fetched, GUILD_TAG)
            .and_then(Fetched::response)
            .filter(|response| response.is_success())
            .and_then(|response| response.json());

        CommandReply::text(
            guild
                .as_ref()
                .and_then(describe)
                .unwrap_or_else(|| "Discord did not send this server's details.".to_owned()),
        )
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use vibecord_plugin_api::{FetchResponse, FetchTarget, Session};

    use super::*;
    use crate::testing::context;

    #[test]
    fn the_guild_is_fetched_with_counts() {
        let session = Session::default();
        let invocation = ChatInvocation {
            command: SERVER_INFO,
            channel_id: Snowflake(2),
            guild_id: Some(Snowflake(60)),
            options: &[],
        };

        let reply = ServerInfo.on_chat_command(context(&session), &invocation);

        assert_eq!(
            reply.fetches[0].target,
            FetchTarget::Discord {
                route: "/guilds/60?with_counts=true".into()
            }
        );
        assert!(
            ServerInfo
                .on_chat_command(
                    context(&session),
                    &ChatInvocation {
                        guild_id: None,
                        ..invocation
                    }
                )
                .content
                .starts_with("Run /server-info")
        );
    }

    #[test]
    fn details_are_listed() {
        let session = Session::default();
        let guild = json!({
            "id": "4194304",
            "name": "Test",
            "owner_id": "7",
            "approximate_member_count": 120,
            "approximate_presence_count": 30,
            "premium_subscription_count": 3,
            "premium_tier": 1,
            "verification_level": 2,
            "explicit_content_filter": 2,
            "mfa_level": 1,
            "roles": [{}, {}],
            "emojis": [{}],
            "stickers": [],
            "preferred_locale": "en-US",
            "features": ["COMMUNITY", "ANIMATED_ICON"],
        });

        let reply = ServerInfo.on_fetched(
            context(&session),
            Invocation::Chat(ChatInvocation {
                command: SERVER_INFO,
                channel_id: Snowflake(2),
                guild_id: Some(Snowflake(4_194_304)),
                options: &[],
            }),
            &[Fetched {
                fetch: Fetch::discord(Method::GET, "/guilds/4194304").tagged(GUILD_TAG),
                result: Ok(FetchResponse {
                    status: 200,
                    content_type: Some("application/json".into()),
                    body: serde_json::to_vec(&guild).unwrap(),
                }),
            }],
        );

        assert_eq!(
            reply.content,
            "## Test\n**Owner:** <@7>\n**Created:** <t:1420070400:f> (<t:1420070400:R>)\n**Members:** 120, 30 online\n**Boosts:** 3 (level 1)\n**Verification:** Medium\n**Explicit media filter:** All members\n**Moderators need two-factor authentication**\n**Roles:** 2 · **Emojis:** 1 · **Stickers:** 0\n**Language:** en-US\n**Features:** Animated Icon, Community"
        );
    }
}
