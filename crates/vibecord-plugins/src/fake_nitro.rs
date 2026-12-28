use serde_json::{Value, json};
use vibecord_plugin_api::{
    Condition, Dispatch, DispatchFlow, HookContext, Options, Plugin, PluginMeta, PluginSettings,
    RequestFlow, RequestHead, RestRequest, RestResponse, Session, SettingSpec, Snowflake,
};
use vibecord_surface::{MediaHosts, Surface};

use crate::{bounded::Bounded, carriers, permissions::ChannelAccess, prose, routes};

const NITRO_PREMIUM_TYPE: u64 = 2;
const HYPERLINKS: &str = "hyperlinks";
const HYPERLINK_TEXT: &str = "hyperlink_text";
const STICKER_SIZE: &str = "sticker_size";
const SKIP_EMBED_CHECK: &str = "skip_embed_check";
const TRANSFORM_RECEIVED: &str = "transform_received";
const NAME_PLACEHOLDER: &str = "{{NAME}}";
const EMBED_LINKS: u64 = 1 << 14;
const REMEMBERED_STICKERS: usize = 5000;
const UNKNOWN_STICKER: &str = "sticker";
const UNKNOWN_EMOJI: &str = "emoji";
const PNG_STICKER: u64 = 1;
const GIF_STICKER: u64 = 4;
const STICKER_SIZES: Options = &[
    ("32", "32 px"),
    ("64", "64 px"),
    ("128", "128 px"),
    ("160", "160 px"),
    ("256", "256 px"),
    ("512", "512 px"),
];
const STICKER_DISPATCHES: &[&str] = &["READY", "GUILD_CREATE", "GUILD_STICKERS_UPDATE"];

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
        SettingSpec::bool(
            "emoji_bypass",
            "Replace emojis you cannot use with image links.",
            true,
        ),
        SettingSpec::bool(
            "sticker_bypass",
            "Replace stickers you cannot use with image links.",
            true,
        ),
        SettingSpec::bool(
            "spoof_premium",
            "Tell this client the account has Nitro so it lets you pick any emoji or sticker. Turning it off takes effect when Discord is restarted.",
            true,
        ),
        SettingSpec::integer(
            "emoji_size",
            "Pixel size requested for emoji images.",
            48,
            16,
            512,
        )
        .requires(&[Condition::On("emoji_bypass")]),
        SettingSpec::bool(
            HYPERLINKS,
            "Send the links hidden behind a name instead of in full.",
            false,
        ),
        SettingSpec::text(
            HYPERLINK_TEXT,
            "The name those links show; {{NAME}} is the emoji's or sticker's name.",
            NAME_PLACEHOLDER,
        )
        .requires(&[Condition::On(HYPERLINKS)]),
        SettingSpec::choice(
            STICKER_SIZE,
            "Pixel size requested for sticker images.",
            "160",
            STICKER_SIZES,
        )
        .requires(&[Condition::On("sticker_bypass")]),
        SettingSpec::bool(
            SKIP_EMBED_CHECK,
            "Send the links even where you may not embed them (they then show as plain links).",
            true,
        ),
        SettingSpec::bool(
            TRANSFORM_RECEIVED,
            "Show other people's emoji and sticker links as emojis and stickers.",
            false,
        ),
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
    link_text: Option<String>,
    sticker_size: String,
    skip_embed_check: bool,
    transform_received: bool,
    sticker_names: Bounded<Snowflake, String>,
    access: ChannelAccess,
}

impl FakeNitro {
    pub fn new(surface: &Surface) -> Self {
        Self {
            media: surface.media.clone(),
            emoji_bypass: true,
            sticker_bypass: true,
            spoof_premium: true,
            emoji_size: 48,
            link_text: None,
            sticker_size: "160".to_owned(),
            skip_embed_check: true,
            transform_received: false,
            sticker_names: Bounded::new(REMEMBERED_STICKERS),
            access: ChannelAccess::default(),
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

    fn masked(&self, name: &str, link: String) -> String {
        match &self.link_text {
            Some(text) => {
                let shown = text.replace(NAME_PLACEHOLDER, name).replace(['[', ']'], "");

                format!("[{shown}]({link})")
            }

            None => link,
        }
    }

    fn may_embed(&self, session: &Session, channel: Option<Snowflake>) -> bool {
        self.skip_embed_check
            || session
                .user_id
                .zip(channel)
                .and_then(|(own, channel)| self.access.in_channel(own, channel))
                .is_none_or(|access| access.permissions & EMBED_LINKS != 0)
    }

    fn learn_stickers(&mut self, data: &Value) {
        let guilds = data.get("guilds").and_then(Value::as_array);
        let holders = guilds.into_iter().flatten().chain(std::iter::once(data));

        for sticker in holders
            .filter_map(|holder| holder.get("stickers").and_then(Value::as_array))
            .flatten()
        {
            if let (Some(id), Some(name)) = (
                Snowflake::field(sticker, "id"),
                sticker.get("name").and_then(Value::as_str),
            ) {
                self.sticker_names.insert(id, name.to_owned());
            }
        }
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
                    output.push_str(&self.masked(emoji.name, self.emoji_link(&emoji)));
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
                let link = format!(
                    "https://{}/stickers/{id}.webp?size={}",
                    self.media.media_proxy, self.sticker_size
                );
                let name = self
                    .sticker_names
                    .get(&id)
                    .map_or(UNKNOWN_STICKER, String::as_str);

                links.push(self.masked(name, link));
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

#[derive(Debug, PartialEq, Eq)]
enum Linked {
    Emoji { id: Snowflake, animated: bool },
    Sticker { id: Snowflake, format: u64 },
}

struct Found {
    linked: Linked,
    name: Option<String>,
    url: String,
    length: usize,
}

impl FakeNitro {
    fn linked(&self, url: &str) -> Option<(Linked, Option<String>)> {
        let rest = url.strip_prefix("https://")?;
        let (host, path) = rest.split_once('/')?;
        let (path, query) = path.split_once('?').unwrap_or((path, ""));
        let (kind, file) = path.split_once('/')?;
        let (id, extension) = file.split_once('.')?;
        let id: Snowflake = id.parse().ok()?;
        let parameter = |key: &str| {
            query
                .split('&')
                .filter_map(|pair| pair.split_once('='))
                .find_map(|(found, value)| (found == key).then_some(value))
        };

        let ours = host == self.media.cdn || host == self.media.media_proxy;

        match kind {
            "emojis" if ours && matches!(extension, "webp" | "png" | "gif") => {
                let animated = extension == "gif" || parameter("animated") == Some("true");

                Some((
                    Linked::Emoji { id, animated },
                    parameter("name").map(str::to_owned),
                ))
            }

            "stickers" if ours && matches!(extension, "webp" | "png" | "gif") => {
                let format = if extension == "gif" {
                    GIF_STICKER
                } else {
                    PNG_STICKER
                };

                Some((Linked::Sticker { id, format }, None))
            }

            _ => None,
        }
    }

    fn found_at(&self, text: &str) -> Option<Found> {
        let (masked, url, length) = match text.strip_prefix('[') {
            Some(rest) => {
                let (shown, after) = rest.split_once("](")?;

                if shown.contains(['\n', '[']) {
                    return None;
                }

                let (url, _) = after.split_once(')')?;

                (Some(shown), url, shown.len() + url.len() + 4)
            }

            None => {
                let end = text
                    .find(|c: char| c.is_whitespace() || matches!(c, '<' | '>' | ')' | '`'))
                    .unwrap_or(text.len());

                (None, &text[..end], end)
            }
        };
        let (linked, name) = self.linked(url)?;

        Some(Found {
            linked,
            name: name.or_else(|| masked.map(str::to_owned)),
            url: url.to_owned(),
            length,
        })
    }

    fn unlink(&self, content: &str) -> Option<(String, Vec<Found>)> {
        let mut output = String::with_capacity(content.len());
        let mut found = Vec::new();
        let mut rest = content;

        while let Some(next) = rest.chars().next() {
            if next == '`'
                && let Some(length) = prose::code_length(rest)
            {
                output.push_str(&rest[..length]);
                rest = &rest[length..];
                continue;
            }

            let suppressed = output.ends_with('<');

            if !suppressed
                && (next == '[' || rest.starts_with("https://"))
                && let Some(link) = self.found_at(rest)
            {
                if let Linked::Emoji { id, animated } = link.linked {
                    let name: String = link
                        .name
                        .as_deref()
                        .unwrap_or_default()
                        .chars()
                        .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
                        .take(32)
                        .collect();
                    let name = if name.len() < 2 { UNKNOWN_EMOJI } else { &name };
                    let prefix = if animated { "a" } else { "" };

                    output.push_str(&format!("<{prefix}:{name}:{id}>"));
                }

                rest = &rest[link.length..];
                found.push(link);
                continue;
            }

            output.push(next);
            rest = &rest[next.len_utf8()..];
        }

        (!found.is_empty()).then(|| (output.trim().to_owned(), found))
    }

    fn transform(&self, session: &Session, message: &mut Value) {
        if carriers::author_of(message).is_some_and(|author| session.is_self(author)) {
            return;
        }

        let Some((content, found)) = message
            .get("content")
            .and_then(Value::as_str)
            .and_then(|content| self.unlink(content))
        else {
            return;
        };

        let stickers: Vec<(Snowflake, u64, String)> = found
            .iter()
            .filter_map(|link| match link.linked {
                Linked::Sticker { id, format } => Some((
                    id,
                    format,
                    link.name.clone().unwrap_or_else(|| {
                        self.sticker_names
                            .get(&id)
                            .map_or_else(|| UNKNOWN_STICKER.to_owned(), Clone::clone)
                    }),
                )),
                Linked::Emoji { .. } => None,
            })
            .collect();

        let Some(object) = message.as_object_mut() else {
            return;
        };

        object.insert("content".into(), Value::String(content));

        if !stickers.is_empty()
            && let Value::Array(items) = object
                .entry("sticker_items")
                .or_insert_with(|| Value::Array(Vec::new()))
        {
            for (id, format, name) in stickers {
                if !items
                    .iter()
                    .any(|item| Snowflake::field(item, "id") == Some(id))
                {
                    items.push(json!({ "id": id.json(), "name": name, "format_type": format }));
                }
            }
        }

        if let Some(Value::Array(embeds)) = object.get_mut("embeds") {
            embeds.retain(|embed| {
                let url = embed.get("url").and_then(Value::as_str);

                !found.iter().any(|link| Some(link.url.as_str()) == url)
            });
        }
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
        self.link_text = settings
            .bool(HYPERLINKS)
            .then(|| settings.text(HYPERLINK_TEXT).to_owned())
            .filter(|text| !text.trim().is_empty());
        self.sticker_size = settings.text(STICKER_SIZE).to_owned();
        self.skip_embed_check = settings.bool(SKIP_EMBED_CHECK);
        self.transform_received = settings.bool(TRANSFORM_RECEIVED);
    }

    fn wants_dispatch(&self, name: &str) -> bool {
        (self.spoof_premium && routes::is_user_carrier(name))
            || (self.link_text.is_some() && STICKER_DISPATCHES.contains(&name))
            || (!self.skip_embed_check && ChannelAccess::wants(name))
            || (self.transform_received && carriers::is_message_event(name))
    }

    fn on_dispatch(&mut self, context: HookContext<'_>, event: &mut Dispatch) -> DispatchFlow {
        if STICKER_DISPATCHES.contains(&event.name.as_str()) {
            self.learn_stickers(&event.data);
        }

        if !self.skip_embed_check
            && ChannelAccess::wants(&event.name)
            && let Some(own) = context.session.user_id
        {
            self.access.observe(own, &event.name, &event.data);
        }

        if self.transform_received && carriers::is_message_event(&event.name) {
            self.transform(context.session, &mut event.data);
        }

        if self.spoof_premium
            && routes::is_user_carrier(&event.name)
            && let Some(user) = routes::user_object(event).and_then(Value::as_object_mut)
        {
            user.insert("premium_type".into(), Value::from(NITRO_PREMIUM_TYPE));
        }

        DispatchFlow::Forward
    }

    fn wants_response(&self, head: &RequestHead) -> bool {
        self.transform_received && routes::is_message_list(head)
    }

    fn on_response(
        &mut self,
        context: HookContext<'_>,
        _head: &RequestHead,
        response: &mut RestResponse,
    ) {
        for message in carriers::page_messages(response) {
            self.transform(context.session, message);
        }
    }

    fn wants_request(&self, head: &RequestHead) -> bool {
        (self.emoji_bypass || self.sticker_bypass)
            && (routes::is_message_send(head) || routes::is_message_edit(head))
    }

    fn on_request(&mut self, context: HookContext<'_>, request: &mut RestRequest) -> RequestFlow {
        let channel = routes::channel_of(&request.head);
        let guild = channel.and_then(|channel| context.session.guild_of_channel(channel));

        if !self.may_embed(context.session, channel) {
            return RequestFlow::Forward;
        }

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

    fn sent(overrides: Value, body: Value) -> Value {
        let mut plugin = configured(FakeNitro::new(&Surface::default()), overrides);
        let session = session();
        let mut ready = Dispatch::new(
            "READY",
            None,
            json!({ "guilds": [{ "stickers": [{ "id": "700", "name": "Wave" }] }] }),
        );
        let mut send = request(Method::POST, "/api/v9/channels/10/messages", body);

        plugin.on_dispatch(context(&session), &mut ready);
        plugin.on_request(context(&session), &mut send);

        send.body.unwrap()
    }

    #[test]
    fn links_can_hide_behind_names_and_stickers_take_a_size() {
        let body = json!({ "content": "<:away:600>", "sticker_ids": ["700"] });
        let plain = sent(json!({}), body.clone());
        let masked = sent(
            json!({ "hyperlinks": true, "sticker_size": "64" }),
            body.clone(),
        );
        let named = sent(
            json!({ "hyperlinks": true, "hyperlink_text": "[{{NAME}}]!" }),
            body,
        );

        assert!(plain["content"].as_str().unwrap().starts_with("https://"));
        assert_eq!(
            masked["content"],
            json!(
                "[away](https://cdn.discordapp.com/emojis/600.webp?size=48&quality=lossless&name=away)\n\
                 [Wave](https://media.discordapp.net/stickers/700.webp?size=64)"
            )
        );
        assert!(
            named["content"]
                .as_str()
                .unwrap()
                .starts_with("[away!](https://")
        );
    }

    fn without_embed_permission(skip: bool) -> Value {
        let mut session = session();
        let mut plugin = configured(
            FakeNitro::new(&Surface::default()),
            json!({ "skip_embed_check": skip }),
        );

        session.user_id = Some(Snowflake(9));

        let mut ready = Dispatch::new(
            "READY",
            None,
            json!({ "guilds": [{
                "id": "1",
                "owner_id": "2",
                "roles": [{ "id": "1", "permissions": "0" }],
                "members": [{ "user_id": "9", "roles": [] }],
                "channels": [{ "id": "10", "type": 0 }],
            }] }),
        );
        let mut send = request(
            Method::POST,
            "/api/v9/channels/10/messages",
            json!({ "content": "<:away:600>" }),
        );

        plugin.on_dispatch(context(&session), &mut ready);
        plugin.on_request(context(&session), &mut send);

        send.body.unwrap()["content"].take()
    }

    #[test]
    fn the_embed_check_keeps_the_emoji_where_links_cannot_embed() {
        assert!(
            without_embed_permission(true)
                .as_str()
                .unwrap()
                .starts_with("https://")
        );
        assert_eq!(without_embed_permission(false), json!("<:away:600>"));
    }

    const RECEIVED: &str = "hi [party](https://cdn.discordapp.com/emojis/600.gif?size=48) \
        https://cdn.discordapp.com/emojis/601.webp?size=48&name=wave \
        `https://cdn.discordapp.com/emojis/602.webp` \
        https://media.discordapp.net/stickers/700.webp?size=160";

    fn received(overrides: Value) -> Value {
        let mut plugin = configured(FakeNitro::new(&Surface::default()), overrides);
        let session = session();
        let mut event = Dispatch::new(
            "MESSAGE_CREATE",
            None,
            json!({
                "author": { "id": "5" },
                "content": RECEIVED,
                "embeds": [{ "url": "https://media.discordapp.net/stickers/700.webp?size=160" }],
            }),
        );

        plugin.on_dispatch(context(&session), &mut event);
        plugin.on_dispatch(context(&session), &mut event);

        event.data
    }

    #[test]
    fn received_fakes_become_emojis_and_stickers_once() {
        let message = received(json!({ "transform_received": true }));

        assert_eq!(
            message["content"],
            json!("hi <a:party:600> <:wave:601> `https://cdn.discordapp.com/emojis/602.webp`")
        );
        assert_eq!(
            message["sticker_items"],
            json!([{ "id": "700", "name": "sticker", "format_type": 1 }])
        );
        assert_eq!(message["embeds"], json!([]));
        assert_eq!(received(json!({}))["content"], json!(RECEIVED));
    }
}
