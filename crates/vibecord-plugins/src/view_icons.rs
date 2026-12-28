use http::Method;
use serde_json::Value;
use vibecord_plugin_api::{
    ChatCommand, ChatInvocation, CommandReply, Fetch, Fetched, HookContext, Invocation,
    MessageCommand, MessageInvocation, Options, Plugin, PluginMeta, PluginSettings, SettingSpec,
    Snowflake,
};
use vibecord_surface::{MediaHosts, Surface};

use crate::avatar;

const VIEW_ICONS: &str = "View Icons";
const SERVER_ICONS: &str = "server-icons";
const PROFILE_TAG: &str = "profile";
const GUILD_TAG: &str = "guild";
const SIZES: [u32; 4] = [512, 1024, 2048, 4096];
const SIZE_OPTIONS: Options = &[
    ("512", "512"),
    ("1024", "1024"),
    ("2048", "2048"),
    ("4096", "4096"),
];
const FORMATS: [&str; 3] = ["png", "webp", "jpg"];
const FORMAT_OPTIONS: Options = &[("png", "PNG"), ("webp", "WebP"), ("jpg", "JPEG")];
const UNAVAILABLE: &str =
    "Discord no longer has this message (it was deleted, or fetching it failed).";

static META: PluginMeta = PluginMeta {
    id: "view-icons",
    name: "View Icons",
    description: "Adds View Icons to the Apps menu and /server-icons: links to a message author's avatar and banner, and to the server's icon, banner and splash.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[MessageCommand {
        name: VIEW_ICONS,
        description: "Links the author's avatar and banner at full size.",
        icon: None,
    }],
    chat_commands: &[ChatCommand {
        name: SERVER_ICONS,
        description: "Link this server's icon, banner and splash at full size",
        options: &[],
    }],
    settings: &[
        SettingSpec::choice(
            "format",
            "The kind of image linked; animated ones are always GIFs.",
            "png",
            FORMAT_OPTIONS,
        ),
        SettingSpec::choice(
            "size",
            "The size of the image, in pixels.",
            "4096",
            SIZE_OPTIONS,
        ),
    ],
};

pub struct ViewIcons {
    media: MediaHosts,
    format: &'static str,
    size: u32,
}

fn text<'a>(object: Option<&'a Value>, key: &str) -> Option<&'a str> {
    object?.get(key)?.as_str().filter(|value| !value.is_empty())
}

impl ViewIcons {
    pub fn new(surface: &Surface) -> Self {
        Self {
            media: surface.media.clone(),
            format: FORMATS[0],
            size: SIZES[3],
        }
    }

    fn image(&self, path: &str, hash: &str) -> String {
        avatar::cdn_image_as(&self.media, path, hash, self.format, self.size)
    }

    fn author_icons(
        &self,
        author: &Value,
        guild: Option<Snowflake>,
        profile: Option<&Value>,
    ) -> String {
        let Some(id) = Snowflake::field(author, "id") else {
            return "This message has no author to show.".to_owned();
        };

        let user = profile
            .and_then(|profile| profile.get("user"))
            .unwrap_or(author);
        let name = text(Some(user), "global_name")
            .or_else(|| text(Some(user), "username"))
            .unwrap_or("Author");

        let avatar = match text(Some(user), "avatar") {
            Some(hash) => self.image(&format!("avatars/{id}"), hash),
            None => avatar::default_avatar(&self.media, user, id),
        };
        let mut links = vec![format!("[Avatar](<{avatar}>)")];

        if let Some(hash) = text(Some(user), "banner") {
            links.push(format!(
                "[Banner](<{}>)",
                self.image(&format!("banners/{id}"), hash)
            ));
        }

        if let Some(guild) = guild {
            let member = profile.and_then(|profile| profile.get("guild_member"));
            let member_profile = profile.and_then(|profile| profile.get("guild_member_profile"));

            if let Some(hash) = text(member, "avatar") {
                links.push(format!(
                    "[Server avatar](<{}>)",
                    self.image(&format!("guilds/{guild}/users/{id}/avatars"), hash)
                ));
            }

            if let Some(hash) = text(member_profile, "banner").or_else(|| text(member, "banner")) {
                links.push(format!(
                    "[Server banner](<{}>)",
                    self.image(&format!("guilds/{guild}/users/{id}/banners"), hash)
                ));
            }
        }

        let mut lines = vec![format!("**{name}**"), links.join(" · ")];

        if profile.is_none() {
            lines.push("-# Discord did not send the profile, so banners are missing.".to_owned());
        }

        lines.join("\n")
    }

    fn guild_icons(&self, guild: &Value) -> String {
        let Some(id) = Snowflake::field(guild, "id") else {
            return "Discord answered without the server.".to_owned();
        };

        let name = text(Some(guild), "name").unwrap_or("This server");
        let links: Vec<String> = [
            ("Icon", "icon", "icons"),
            ("Banner", "banner", "banners"),
            ("Invite splash", "splash", "splashes"),
            ("Discovery splash", "discovery_splash", "discovery-splashes"),
        ]
        .into_iter()
        .filter_map(|(label, key, path)| {
            let hash = text(Some(guild), key)?;

            Some(format!(
                "[{label}](<{}>)",
                self.image(&format!("{path}/{id}"), hash)
            ))
        })
        .collect();

        if links.is_empty() {
            return format!("**{name}** has no icon, banner or splash.");
        }

        format!("**{name}**\n{}", links.join(" · "))
    }
}

fn fetched_json(fetched: &[Fetched], tag: &str) -> Option<Value> {
    Fetched::tagged(fetched, tag)?.success()?.json()
}

impl Plugin for ViewIcons {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn configure(&mut self, settings: &PluginSettings) {
        self.format = FORMATS[settings.choice_index("format")];
        self.size = SIZES[settings.choice_index("size")];
    }

    fn on_message_command(
        &mut self,
        _context: HookContext<'_>,
        invocation: &MessageInvocation<'_>,
    ) -> CommandReply {
        let Some(author_id) = invocation
            .message
            .and_then(|message| message.get("author"))
            .and_then(|author| Snowflake::field(author, "id"))
        else {
            return CommandReply::text(UNAVAILABLE);
        };

        let route = match invocation.guild_id {
            Some(guild) => format!("/users/{author_id}/profile?guild_id={guild}"),
            None => format!("/users/{author_id}/profile"),
        };

        CommandReply::fetching(vec![Fetch::discord(Method::GET, route).tagged(PROFILE_TAG)])
    }

    fn on_chat_command(
        &mut self,
        _context: HookContext<'_>,
        invocation: &ChatInvocation<'_>,
    ) -> CommandReply {
        let Some(guild) = invocation.guild_id else {
            return CommandReply::text("Run /server-icons in a server's channel.");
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
        match invocation {
            Invocation::Message(invocation) => {
                let Some(author) = invocation.message.and_then(|message| message.get("author"))
                else {
                    return CommandReply::text(UNAVAILABLE);
                };

                let profile = fetched_json(fetched, PROFILE_TAG);

                CommandReply::text(self.author_icons(author, invocation.guild_id, profile.as_ref()))
            }

            Invocation::Chat(_) => match fetched_json(fetched, GUILD_TAG) {
                Some(guild) => CommandReply::text(self.guild_icons(&guild)),
                None => CommandReply::text("Discord did not send this server's details."),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use vibecord_plugin_api::{FetchResponse, FetchTarget, Session};

    use super::*;
    use crate::testing::{configured, context};

    fn plugin() -> ViewIcons {
        ViewIcons::new(&Surface::default())
    }

    fn answered(tag: &str, body: Value) -> Fetched {
        Fetched {
            fetch: Fetch::discord(Method::GET, "/x").tagged(tag),
            result: Ok(FetchResponse {
                status: 200,
                content_type: Some("application/json".into()),
                body: serde_json::to_vec(&body).unwrap(),
            }),
        }
    }

    fn message_invocation(message: &Value) -> MessageInvocation<'_> {
        MessageInvocation {
            command: VIEW_ICONS,
            message_id: Snowflake(1),
            channel_id: Snowflake(2),
            guild_id: Some(Snowflake(60)),
            message: Some(message),
        }
    }

    #[test]
    fn the_author_profile_is_fetched_with_the_guild() {
        let session = Session::default();
        let message = json!({ "author": { "id": "7" } });

        let reply = plugin().on_message_command(context(&session), &message_invocation(&message));

        assert_eq!(
            reply.fetches[0].target,
            FetchTarget::Discord {
                route: "/users/7/profile?guild_id=60".into()
            }
        );
    }

    #[test]
    fn avatar_banner_and_server_icons_are_linked_full_size() {
        let session = Session::default();
        let message = json!({ "author": { "id": "7", "avatar": "old" } });
        let profile = json!({
            "user": { "id": "7", "global_name": "Alice", "avatar": "a_anim", "banner": "ban" },
            "guild_member": { "avatar": "srv" },
            "guild_member_profile": { "banner": "a_srvban" },
        });

        let reply = plugin().on_fetched(
            context(&session),
            Invocation::Message(message_invocation(&message)),
            &[answered(PROFILE_TAG, profile)],
        );

        assert_eq!(
            reply.content,
            "**Alice**\n[Avatar](<https://cdn.discordapp.com/avatars/7/a_anim.gif?size=4096>) · [Banner](<https://cdn.discordapp.com/banners/7/ban.png?size=4096>) · [Server avatar](<https://cdn.discordapp.com/guilds/60/users/7/avatars/srv.png?size=4096>) · [Server banner](<https://cdn.discordapp.com/guilds/60/users/7/banners/a_srvban.gif?size=4096>)"
        );
    }

    #[test]
    fn without_a_profile_the_message_author_still_shows() {
        let session = Session::default();
        let message =
            json!({ "author": { "id": "4194304", "username": "bob", "discriminator": "0" } });

        let reply = plugin().on_fetched(
            context(&session),
            Invocation::Message(message_invocation(&message)),
            &[],
        );

        assert_eq!(
            reply.content,
            "**bob**\n[Avatar](<https://cdn.discordapp.com/embed/avatars/1.png>)\n-# Discord did not send the profile, so banners are missing."
        );
    }

    #[test]
    fn server_icons_list_what_the_guild_has() {
        let session = Session::default();
        let options = [];
        let invocation = ChatInvocation {
            command: SERVER_ICONS,
            channel_id: Snowflake(2),
            guild_id: Some(Snowflake(60)),
            options: &options,
        };
        let mut plugin = plugin();

        assert_eq!(
            plugin
                .on_chat_command(context(&session), &invocation)
                .fetches[0]
                .target,
            FetchTarget::Discord {
                route: "/guilds/60".into()
            }
        );

        let reply = plugin.on_fetched(
            context(&session),
            Invocation::Chat(invocation),
            &[answered(
                GUILD_TAG,
                json!({ "id": "60", "name": "Test", "icon": "ic", "splash": "sp", "banner": null }),
            )],
        );

        assert_eq!(
            reply.content,
            "**Test**\n[Icon](<https://cdn.discordapp.com/icons/60/ic.png?size=4096>) · [Invite splash](<https://cdn.discordapp.com/splashes/60/sp.png?size=4096>)"
        );
        assert_eq!(
            plugin
                .on_chat_command(
                    context(&session),
                    &ChatInvocation {
                        guild_id: None,
                        ..invocation
                    }
                )
                .content,
            "Run /server-icons in a server's channel."
        );
    }

    #[test]
    fn format_and_size_shape_every_link_but_animated_ones_stay_gifs() {
        let guild = json!({ "id": "60", "name": "T", "icon": "ic", "banner": "a_ban" });
        let plugin = configured(plugin(), json!({ "format": "webp", "size": "512" }));

        assert_eq!(
            plugin.guild_icons(&guild),
            "**T**\n[Icon](<https://cdn.discordapp.com/icons/60/ic.webp?size=512>) · [Banner](<https://cdn.discordapp.com/banners/60/a_ban.gif?size=512>)"
        );
        assert!(
            configured(self::plugin(), json!({}))
                .guild_icons(&guild)
                .contains("/icons/60/ic.png?size=4096")
        );
    }

    #[test]
    fn every_choice_has_its_value() {
        let sizes = SIZES.map(|size| size.to_string());

        assert_eq!(
            SIZE_OPTIONS
                .iter()
                .map(|(value, _)| *value)
                .collect::<Vec<_>>(),
            sizes
        );
        assert_eq!(
            FORMAT_OPTIONS
                .iter()
                .map(|(value, _)| *value)
                .collect::<Vec<_>>(),
            FORMATS
        );
    }
}
