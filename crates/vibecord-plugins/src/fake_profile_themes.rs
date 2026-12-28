use serde_json::{Value, json};
use vibecord_plugin_api::{
    ChatCommand, ChatInvocation, ChatOption, ChatOptionKind, CommandReply, HookContext, Plugin,
    PluginMeta, PluginSettings, RequestHead, RestResponse, SettingSpec,
};

use crate::{markdown, routes};

const PROFILE_THEME: &str = "profile-theme";
const PRIMARY: &str = "primary";
const ACCENT: &str = "accent";
const TAG_OFFSET: u32 = 0xE0000;
const PRINTABLE: std::ops::RangeInclusive<u32> = 0x20..=0x7F;
const PROFILE_SECTIONS: &[&str] = &["user_profile", "guild_member_profile"];
const THEME_FIELD: &str = "theme_colors";
const BIO_FIELD: &str = "bio";

static META: PluginMeta = PluginMeta {
    id: "fake-profile-themes",
    name: "Fake Profile Themes",
    description: "Shows the profile theme colours hidden in a bio as invisible characters, the way Vencord's Fake Profile Themes writes them, and makes them with /profile-theme.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[],
    chat_commands: &[ChatCommand {
        name: PROFILE_THEME,
        description: "Make the invisible text that gives your profile theme colours",
        options: &[
            ChatOption {
                name: PRIMARY,
                description: "Primary colour as hex, such as #5865f2",
                kind: ChatOptionKind::Text,
                required: true,
            },
            ChatOption {
                name: ACCENT,
                description: "Accent colour as hex, such as #eb459e",
                kind: ChatOptionKind::Text,
                required: true,
            },
        ],
    }],
    settings: &[SettingSpec::bool(
        "nitro_first",
        "When a profile has both, keep its Nitro theme over the one hidden in the bio.",
        true,
    )],
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Theme {
    primary: u32,
    accent: u32,
}

impl Theme {
    fn hidden_in(bio: &str) -> Option<Self> {
        let revealed: String = bio
            .chars()
            .filter_map(|character| {
                let code = u32::from(character).checked_sub(TAG_OFFSET)?;

                PRINTABLE
                    .contains(&code)
                    .then(|| char::from_u32(code))
                    .flatten()
            })
            .collect();

        let start = revealed.find("[#")?;
        let (primary, rest) = revealed[start + 2..].split_once(",#")?;
        let (accent, _) = rest.split_once(']')?;

        Some(Self {
            primary: parse_colour(primary)?,
            accent: parse_colour(accent)?,
        })
    }

    fn hidden_text(self) -> String {
        format!("[#{:06x},#{:06x}]", self.primary, self.accent)
            .chars()
            .filter_map(|character| char::from_u32(u32::from(character) + TAG_OFFSET))
            .collect()
    }
}

fn parse_colour(text: &str) -> Option<u32> {
    let digits = text.trim().trim_start_matches('#');

    if digits.is_empty() || digits.len() > 6 || !digits.bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        return None;
    }

    u32::from_str_radix(digits, 16).ok()
}

fn has_theme(profile: &Value) -> bool {
    profile
        .get(THEME_FIELD)
        .and_then(Value::as_array)
        .is_some_and(|colours| !colours.is_empty())
}

pub struct FakeProfileThemes {
    nitro_first: bool,
}

impl Default for FakeProfileThemes {
    fn default() -> Self {
        Self { nitro_first: true }
    }
}

impl Plugin for FakeProfileThemes {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn configure(&mut self, settings: &PluginSettings) {
        self.nitro_first = settings.bool("nitro_first");
    }

    fn wants_response(&self, head: &RequestHead) -> bool {
        routes::is_profile(head)
    }

    fn on_response(
        &mut self,
        _context: HookContext<'_>,
        _head: &RequestHead,
        response: &mut RestResponse,
    ) {
        let Some(body) = response.body.as_mut() else {
            return;
        };

        for section in PROFILE_SECTIONS {
            let Some(profile) = body.get_mut(*section) else {
                continue;
            };

            if self.nitro_first && has_theme(profile) {
                continue;
            }

            let Some(theme) = profile
                .get(BIO_FIELD)
                .and_then(Value::as_str)
                .and_then(Theme::hidden_in)
            else {
                continue;
            };

            if let Some(profile) = profile.as_object_mut() {
                profile.insert(THEME_FIELD.to_owned(), json!([theme.primary, theme.accent]));
            }
        }
    }

    fn on_chat_command(
        &mut self,
        _context: HookContext<'_>,
        invocation: &ChatInvocation<'_>,
    ) -> CommandReply {
        let colour = |name: &str| invocation.text(name).and_then(parse_colour);

        let (Some(primary), Some(accent)) = (colour(PRIMARY), colour(ACCENT)) else {
            return CommandReply::text(
                "Give both colours as hex, such as `#5865f2` and `#eb459e`.",
            );
        };

        let theme = Theme { primary, accent };

        CommandReply::text(format!(
            "Copy the invisible text in the box below to the end of your bio:\n```\n{}\n```\n{}",
            theme.hidden_text(),
            markdown::subtext(&format!(
                "Shows your profile in #{primary:06x} and #{accent:06x} to vibecord and Vencord users with Fake Profile Themes on."
            ))
        ))
    }
}

#[cfg(test)]
mod tests {
    use http::Method;
    use vibecord_plugin_api::{Session, Snowflake};

    use super::*;
    use crate::testing::{configured, context, head};

    fn hidden(text: &str) -> String {
        text.chars()
            .map(|character| char::from_u32(u32::from(character) + TAG_OFFSET).unwrap())
            .collect()
    }

    fn profile_with(bio: &str, theme: Value) -> RestResponse {
        RestResponse {
            status: 200,
            body: Some(json!({
                "user": { "id": "7" },
                "user_profile": { "bio": bio, "theme_colors": theme },
            })),
        }
    }

    fn rewritten(mut response: RestResponse) -> Value {
        let session = Session::default();
        let profile_head = head(Method::GET, "/api/v9/users/7/profile");
        let mut plugin = configured(FakeProfileThemes::default(), json!({}));

        assert!(plugin.wants_response(&profile_head));

        plugin.on_response(context(&session), &profile_head, &mut response);

        response.body.unwrap()
    }

    #[test]
    fn a_theme_hidden_in_the_bio_becomes_the_profile_theme() {
        let bio = format!("hello {}", hidden("[#5865f2,#eb459e]"));

        let body = rewritten(profile_with(&bio, Value::Null));

        assert_eq!(
            body["user_profile"]["theme_colors"],
            json!([0x5865f2, 0xeb459e])
        );
    }

    #[test]
    fn a_real_theme_wins_and_a_plain_bio_is_left_alone() {
        let bio = hidden("[#5865f2,#eb459e]");

        assert_eq!(
            rewritten(profile_with(&bio, json!([1, 2])))["user_profile"]["theme_colors"],
            json!([1, 2])
        );
        assert_eq!(
            rewritten(profile_with("[#5865f2,#eb459e]", Value::Null))["user_profile"]["theme_colors"],
            Value::Null
        );
        assert_eq!(
            rewritten(profile_with(&hidden("[#zz,#00]"), Value::Null))["user_profile"]["theme_colors"],
            Value::Null
        );
    }

    #[test]
    fn the_command_writes_text_the_decoder_reads_back() {
        let session = Session::default();
        let options = vec![
            (PRIMARY.to_owned(), json!("#5865F2")),
            (ACCENT.to_owned(), json!("eb459e")),
        ];
        let mut plugin = FakeProfileThemes::default();

        let reply = plugin.on_chat_command(
            context(&session),
            &ChatInvocation {
                command: PROFILE_THEME,
                channel_id: Snowflake(1),
                guild_id: None,
                options: &options,
            },
        );

        assert_eq!(
            Theme::hidden_in(&reply.content),
            Some(Theme {
                primary: 0x5865f2,
                accent: 0xeb459e
            })
        );
        assert!(reply.content.contains(&hidden("[#5865f2,#eb459e]")));
    }

    #[test]
    fn colours_must_be_hex() {
        assert_eq!(parse_colour("#fff"), Some(0xfff));
        assert_eq!(parse_colour("1234567"), None);
        assert_eq!(parse_colour("#"), None);
        assert_eq!(parse_colour("blue"), None);
    }

    #[test]
    fn the_bio_wins_over_a_real_theme_when_nitro_is_not_first() {
        let session = Session::default();
        let profile_head = head(Method::GET, "/api/v9/users/7/profile");
        let mut plugin = configured(
            FakeProfileThemes::default(),
            json!({ "nitro_first": false }),
        );
        let mut response = profile_with(&hidden("[#5865f2,#eb459e]"), json!([1, 2]));
        let mut plain = profile_with("no colours", json!([1, 2]));

        plugin.on_response(context(&session), &profile_head, &mut response);
        plugin.on_response(context(&session), &profile_head, &mut plain);

        assert_eq!(
            response.body.unwrap()["user_profile"]["theme_colors"],
            json!([0x5865f2, 0xeb459e])
        );
        assert_eq!(
            plain.body.unwrap()["user_profile"]["theme_colors"],
            json!([1, 2])
        );
    }
}
