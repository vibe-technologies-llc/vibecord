use http::Method;
use serde_json::Value;
use vibecord_plugin_api::{
    CommandReply, Fetch, Fetched, HookContext, Invocation, MessageCommand, MessageInvocation,
    Plugin, PluginMeta, Snowflake,
};

use crate::{markdown, target};

const COLORS: &str = "Profile Colors";
const PROFILE_TAG: &str = "profile";
const RGB_MASK: u64 = 0x00ff_ffff;

static META: PluginMeta = PluginMeta {
    id: "copy-profile-colors",
    name: "Copy Profile Colors",
    description: "Adds Profile Colors to the Apps menu: the hex codes of the message author's profile theme, ready to copy.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[MessageCommand {
        name: COLORS,
        description: "Shows the author's profile theme colours.",
        icon: None,
    }],
    chat_commands: &[],
    settings: &[],
};

pub struct CopyProfileColors;

fn colors(profile: &Value, section: &str) -> Option<String> {
    let codes: Vec<String> = profile
        .get(section)?
        .get("theme_colors")?
        .as_array()?
        .iter()
        .filter_map(Value::as_u64)
        .map(|color| format!("#{:06X}", color & RGB_MASK))
        .collect();

    (!codes.is_empty()).then(|| markdown::code_block("", &codes.join("\n")))
}

fn describe(author: Snowflake, profile: &Value) -> String {
    let sections: Vec<String> = [
        ("Profile", "user_profile"),
        ("Server profile", "guild_member_profile"),
    ]
    .into_iter()
    .filter_map(|(label, section)| {
        colors(profile, section).map(|block| format!("**{label}**\n{block}"))
    })
    .collect();

    if sections.is_empty() {
        return format!("<@{author}> has no profile theme colours.");
    }

    format!("Theme colours of <@{author}>\n{}", sections.join("\n"))
}

impl Plugin for CopyProfileColors {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn on_message_command(
        &mut self,
        _context: HookContext<'_>,
        invocation: &MessageInvocation<'_>,
    ) -> CommandReply {
        let Some(author) = target::author_of(invocation) else {
            return CommandReply::text(target::UNAVAILABLE);
        };
        let server = invocation
            .guild_id
            .map_or_else(String::new, |guild| format!("?guild_id={guild}"));

        CommandReply::fetching(vec![
            Fetch::discord(Method::GET, format!("/users/{author}/profile{server}"))
                .tagged(PROFILE_TAG),
        ])
    }

    fn on_fetched(
        &mut self,
        _context: HookContext<'_>,
        invocation: Invocation<'_>,
        fetched: &[Fetched],
    ) -> CommandReply {
        let author = match invocation {
            Invocation::Message(invocation) => target::author_of(&invocation),
            Invocation::Chat(_) => None,
        };
        let Some(author) = author else {
            return CommandReply::text(target::UNAVAILABLE);
        };

        CommandReply::text(
            Fetched::tagged(fetched, PROFILE_TAG)
                .and_then(Fetched::success_json)
                .map_or_else(
                    || "Discord did not send this profile.".to_owned(),
                    |profile| describe(author, &profile),
                ),
        )
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use vibecord_plugin_api::{FetchTarget, Session};

    use super::*;
    use crate::testing::context;

    #[test]
    fn the_profile_is_fetched_with_the_server() {
        let session = Session::default();
        let message = json!({ "author": { "id": "7" } });
        let invocation = MessageInvocation {
            command: COLORS,
            message_id: Snowflake(9),
            channel_id: Snowflake(5),
            guild_id: Some(Snowflake(1)),
            message: Some(&message),
        };

        let reply = CopyProfileColors.on_message_command(context(&session), &invocation);

        assert_eq!(
            reply.fetches[0].target,
            FetchTarget::Discord {
                route: "/users/7/profile?guild_id=1".into()
            }
        );
    }

    #[test]
    fn two_colours_are_answered_as_hex() {
        let profile = json!({
            "user_profile": { "theme_colors": [5_793_266, 255] },
            "guild_member_profile": { "theme_colors": null },
        });

        assert_eq!(
            describe(Snowflake(7), &profile),
            "Theme colours of <@7>\n**Profile**\n```\n#5865F2\n#0000FF\n```"
        );
    }

    #[test]
    fn unthemed_and_malformed_profiles_say_so() {
        for profile in [
            json!({}),
            json!({ "user_profile": { "theme_colors": [] } }),
            json!({ "user_profile": { "theme_colors": "red" } }),
        ] {
            assert_eq!(
                describe(Snowflake(7), &profile),
                "<@7> has no profile theme colours."
            );
        }
    }
}
