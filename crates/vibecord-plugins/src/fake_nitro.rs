use serde_json::Value;
use vibecord_plugin_api::{
    Dispatch, DispatchFlow, HookContext, Plugin, PluginMeta, PluginSettings, RequestFlow,
    RequestHead, RestRequest, Session, SettingKind, SettingSpec, Snowflake,
};
use vibecord_surface::{MediaHosts, Surface};

use crate::routes;

const NITRO_PREMIUM_TYPE: u64 = 2;

static META: PluginMeta = PluginMeta {
    id: "fake-nitro",
    name: "Fake Nitro",
    description: "Sends emojis and stickers you cannot use as links, and lets the client offer Nitro-only pickers.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[],
    chat_commands: &[],
    settings: &[
        SettingSpec {
            key: "emoji_bypass",
            description: "Replace emojis you cannot use with image links.",
            kind: SettingKind::Bool { default: true },
        },
        SettingSpec {
            key: "sticker_bypass",
            description: "Replace stickers you cannot use with image links.",
            kind: SettingKind::Bool { default: true },
        },
        SettingSpec {
            key: "spoof_premium",
            description: "Tell this client the account has Nitro so it lets you pick any emoji or sticker.",
            kind: SettingKind::Bool { default: true },
        },
        SettingSpec {
            key: "emoji_size",
            description: "Pixel size requested for emoji images.",
            kind: SettingKind::Integer {
                default: 48,
                min: 16,
                max: 512,
            },
        },
    ],
};

#[derive(Clone, Debug, PartialEq, Eq)]
struct CustomEmoji<'a> {
    animated: bool,
    name: &'a str,
    id: Snowflake,
    length: usize,
}

fn parse_emoji(text: &str) -> Option<CustomEmoji<'_>> {
    let inner = text.strip_prefix('<')?;
    let (animated, inner) = match inner.strip_prefix("a:") {
        Some(rest) => (true, rest),
        None => (false, inner.strip_prefix(':')?),
    };

    let (name, rest) = inner.split_once(':')?;
    let (id, _) = rest.split_once('>')?;

    let valid_name = !name.is_empty()
        && name.len() <= 32
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_');
    let valid_id = !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_digit());

    if !(valid_name && valid_id) {
        return None;
    }

    let length = 1 + usize::from(animated) + 1 + name.len() + 1 + id.len() + 1;

    Some(CustomEmoji {
        animated,
        name,
        id: id.parse().ok()?,
        length,
    })
}

pub struct FakeNitro {
    media: MediaHosts,
    emoji_bypass: bool,
    sticker_bypass: bool,
    spoof_premium: bool,
    emoji_size: i64,
}

impl FakeNitro {
    pub fn new(surface: &Surface) -> Self {
        Self {
            media: surface.media.clone(),
            emoji_bypass: true,
            sticker_bypass: true,
            spoof_premium: true,
            emoji_size: 48,
        }
    }
}

impl FakeNitro {
    fn can_use_emoji(session: &Session, guild: Option<Snowflake>, emoji: &CustomEmoji<'_>) -> bool {
        if session.premium.has_global_emoji() {
            return true;
        }

        !emoji.animated && guild.is_some() && session.emoji_guilds.get(&emoji.id).copied() == guild
    }

    fn can_use_sticker(session: &Session, guild: Option<Snowflake>, sticker: Snowflake) -> bool {
        match session.sticker_guilds.get(&sticker) {
            None => true,
            Some(_) if session.premium.has_global_emoji() => true,
            Some(owner) => Some(*owner) == guild,
        }
    }

    fn emoji_link(&self, emoji: &CustomEmoji<'_>) -> String {
        let extension = if emoji.animated { "gif" } else { "webp" };

        format!(
            "https://{}/emojis/{}.{extension}?size={}&quality=lossless&name={}",
            self.media.cdn, emoji.id, self.emoji_size, emoji.name
        )
    }

    fn rewrite_emojis(
        &self,
        session: &Session,
        guild: Option<Snowflake>,
        content: &str,
    ) -> Option<String> {
        let mut output = String::with_capacity(content.len());
        let mut changed = false;
        let mut rest = content;

        while let Some(start) = rest.find('<') {
            output.push_str(&rest[..start]);

            let candidate = &rest[start..];

            match parse_emoji(candidate) {
                Some(emoji) if !Self::can_use_emoji(session, guild, &emoji) => {
                    output.push_str(&self.emoji_link(&emoji));
                    rest = &candidate[emoji.length..];
                    changed = true;
                }
                Some(emoji) => {
                    output.push_str(&candidate[..emoji.length]);
                    rest = &candidate[emoji.length..];
                }
                None => {
                    output.push('<');
                    rest = &candidate[1..];
                }
            }
        }

        output.push_str(rest);

        changed.then_some(output)
    }

    fn rewrite_stickers(
        &self,
        session: &Session,
        guild: Option<Snowflake>,
        body: &mut serde_json::Map<String, Value>,
    ) -> Vec<String> {
        let Some(Value::Array(stickers)) = body.get_mut("sticker_ids") else {
            return Vec::new();
        };

        let mut links = Vec::new();

        stickers.retain(|sticker| match Snowflake::from_json(sticker) {
            Some(id) if !Self::can_use_sticker(session, guild, id) => {
                links.push(format!(
                    "https://{}/stickers/{id}.webp?size=160",
                    self.media.media_proxy
                ));
                false
            }
            _ => true,
        });

        if stickers.is_empty() {
            body.remove("sticker_ids");
        }

        links
    }
}

impl Plugin for FakeNitro {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn configure(&mut self, settings: &PluginSettings) {
        self.emoji_bypass = settings.bool("emoji_bypass");
        self.sticker_bypass = settings.bool("sticker_bypass");
        self.spoof_premium = settings.bool("spoof_premium");
        self.emoji_size = settings.integer("emoji_size");
    }

    fn wants_dispatch(&self, name: &str) -> bool {
        self.spoof_premium && routes::is_user_carrier(name)
    }

    fn on_dispatch(&mut self, _context: HookContext<'_>, event: &mut Dispatch) -> DispatchFlow {
        if let Some(user) = routes::user_object(event).and_then(Value::as_object_mut) {
            user.insert("premium_type".into(), Value::from(NITRO_PREMIUM_TYPE));
        }

        DispatchFlow::Forward
    }

    fn wants_request(&self, head: &RequestHead) -> bool {
        (self.emoji_bypass || self.sticker_bypass)
            && (routes::is_message_send(head) || routes::is_message_edit(head))
    }

    fn on_request(&mut self, context: HookContext<'_>, request: &mut RestRequest) -> RequestFlow {
        let guild = routes::channel_of(&request.head)
            .and_then(|channel| context.session.guild_of_channel(channel));

        let Some(body) = request.body.as_mut().and_then(Value::as_object_mut) else {
            return RequestFlow::Forward;
        };

        let mut content = body
            .get("content")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let mut changed = false;

        if self.emoji_bypass
            && let Some(rewritten) = self.rewrite_emojis(context.session, guild, &content)
        {
            content = rewritten;
            changed = true;
        }

        if self.sticker_bypass {
            for link in self.rewrite_stickers(context.session, guild, body) {
                if !content.is_empty() {
                    content.push('\n');
                }

                content.push_str(&link);
                changed = true;
            }
        }

        if changed {
            body.insert("content".into(), Value::String(content));
        }

        RequestFlow::Forward
    }
}

#[cfg(test)]
mod tests {
    use http::Method;
    use serde_json::json;
    use vibecord_plugin_api::PremiumType;

    use super::*;
    use crate::testing::{configured, context, request};

    fn session() -> Session {
        let mut session = Session::default();

        session.channel_guilds.insert(Snowflake(10), Snowflake(1));
        session.emoji_guilds.insert(Snowflake(500), Snowflake(1));
        session.emoji_guilds.insert(Snowflake(600), Snowflake(2));
        session.sticker_guilds.insert(Snowflake(700), Snowflake(2));
        session
    }

    #[test]
    fn parses_custom_emoji_tokens() {
        assert_eq!(
            parse_emoji("<a:party:123> tail"),
            Some(CustomEmoji {
                animated: true,
                name: "party",
                id: Snowflake(123),
                length: 13
            })
        );
        assert_eq!(parse_emoji("<:x:12>").map(|emoji| emoji.length), Some(7));
        assert_eq!(parse_emoji("<@123>"), None);
        assert_eq!(parse_emoji("<:bad name:1>"), None);
        assert_eq!(parse_emoji("<:x:1a>"), None);
    }

    #[test]
    fn replaces_only_unusable_emojis() {
        let session = session();
        let mut plugin = configured(FakeNitro::new(&Surface::default()), json!({}));
        let mut send = request(
            Method::POST,
            "/api/v9/channels/10/messages",
            json!({ "content": "<:home:500> <:away:600> <a:dance:500> <@1>" }),
        );

        plugin.on_request(context(&session), &mut send);

        assert_eq!(
            send.body.unwrap()["content"],
            json!(
                "<:home:500> https://cdn.discordapp.com/emojis/600.webp?size=48&quality=lossless&name=away \
                 https://cdn.discordapp.com/emojis/500.gif?size=48&quality=lossless&name=dance <@1>"
            )
        );
    }

    #[test]
    fn nitro_accounts_are_left_alone() {
        let mut session = session();

        session.premium = PremiumType::Nitro;

        let mut plugin = configured(FakeNitro::new(&Surface::default()), json!({}));
        let body = json!({ "content": "<a:away:600>", "sticker_ids": ["700"] });
        let mut send = request(Method::POST, "/api/v9/channels/10/messages", body.clone());

        plugin.on_request(context(&session), &mut send);

        assert_eq!(send.body.unwrap(), body);
    }

    #[test]
    fn foreign_stickers_become_links() {
        let session = session();
        let mut plugin = configured(FakeNitro::new(&Surface::default()), json!({}));
        let mut send = request(
            Method::POST,
            "/api/v9/channels/10/messages",
            json!({ "content": "", "sticker_ids": ["700", "800"] }),
        );

        plugin.on_request(context(&session), &mut send);

        let body = send.body.unwrap();

        assert_eq!(body["sticker_ids"], json!(["800"]));
        assert_eq!(
            body["content"],
            json!("https://media.discordapp.net/stickers/700.webp?size=160")
        );
    }

    #[test]
    fn spoofs_premium_on_ready() {
        let session = Session::default();
        let mut plugin = configured(FakeNitro::new(&Surface::default()), json!({}));
        let mut ready = Dispatch::new(
            "READY",
            Some(1),
            json!({ "user": { "id": "1", "premium_type": 0 } }),
        );

        plugin.on_dispatch(context(&session), &mut ready);

        assert_eq!(ready.data["user"]["premium_type"], json!(2));
        assert!(
            !configured(
                FakeNitro::new(&Surface::default()),
                json!({ "spoof_premium": false })
            )
            .wants_dispatch("READY")
        );
    }
}
