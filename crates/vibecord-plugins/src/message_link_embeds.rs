use std::collections::HashSet;

use http::Method;
use serde_json::{Value, json};
use vibecord_plugin_api::{
    Dispatch, DispatchFlow, Effect, Fetch, Fetched, HookContext, Plugin, PluginMeta,
    PluginSettings, RequestHead, RestResponse, Session, SettingSpec, Snowflake, Timestamp,
};
use vibecord_surface::{MediaHosts, Surface};

use crate::{
    avatar,
    background::{self, Lookups, Settled, Waiting},
    routes,
};

const SCHEMES: &[&str] = &["https://", "http://"];
const CHANNELS_PATH: &str = "/channels/";
const DIRECT_MESSAGES: &str = "@me";
const SUPPRESSED_LINK_OPENER: &str = "<";
const MAX_LINKS_PER_MESSAGE: usize = 5;
const MAX_FETCHES_PER_PAGE: usize = 10;
const REMEMBERED: usize = 500;
const DESCRIPTION_LIMIT: usize = 1000;
const COMPACT_LIMIT: usize = 200;
const AVATAR_SIZE: u32 = 64;
const IGNORED_IDS: &str = "ignored_ids";
const LIST_MODE: &str = "list_mode";
const ONLY: &str = "only";
const STYLE: &str = "style";
const COMPACT: &str = "compact";
const SUPPRESS_EMBEDS: u64 = 1 << 2;
const IMAGE_EXTENSIONS: &[&str] = &["png", "jpg", "jpeg", "gif", "webp"];

static META: PluginMeta = PluginMeta {
    id: "message-link-embeds",
    name: "Message Link Embeds",
    description: "Shows a preview of the message a Discord message link points to under the message that links it, fetched from Discord with your session.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[],
    chat_commands: &[],
    settings: &[
        SettingSpec::bool(
            "in_history",
            "Also preview links in older messages Discord loads when you scroll.",
            true,
        ),
        SettingSpec::text(
            IGNORED_IDS,
            "Server, channel or user ids, separated by commas, that the list below is about.",
            "",
        ),
        SettingSpec::choice(
            LIST_MODE,
            "What the listed ids are.",
            "ignore",
            &[
                ("ignore", "Never previewed"),
                (ONLY, "The only ones previewed"),
            ],
        ),
        SettingSpec::choice(
            STYLE,
            "How a preview looks.",
            "full",
            &[("full", "Full"), (COMPACT, "Compact, like AutoMod's")],
        ),
    ],
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Link {
    guild: Option<Snowflake>,
    channel: Snowflake,
    message: Snowflake,
}

impl Link {
    fn url(&self, host: &str) -> String {
        let guild = self
            .guild
            .map_or_else(|| DIRECT_MESSAGES.to_owned(), |guild| guild.to_string());

        format!(
            "https://{host}/channels/{guild}/{}/{}",
            self.channel, self.message
        )
    }

    fn fetch(&self) -> Fetch {
        Fetch::discord(
            Method::GET,
            format!(
                "/channels/{}/messages?around={}&limit=1",
                self.channel, self.message
            ),
        )
        .tagged(self.message.to_string())
    }
}

fn previews_for(previews: &Lookups<Snowflake, Option<Value>, Link>, links: &[Link]) -> Vec<Value> {
    links
        .iter()
        .filter_map(|link| previews.known(&link.message))
        .flatten()
        .cloned()
        .collect()
}

pub struct MessageLinkEmbeds {
    media: MediaHosts,
    canonical: String,
    hosts: Vec<String>,
    in_history: bool,
    ignored: HashSet<Snowflake>,
    only_listed: bool,
    compact: bool,
    linking: Waiting<Vec<Link>>,
    previews: Lookups<Snowflake, Option<Value>, Link>,
    effects: Vec<Effect>,
}

fn suppressed(message: &Value) -> bool {
    message
        .get("flags")
        .and_then(Value::as_u64)
        .is_some_and(|flags| flags & SUPPRESS_EMBEDS != 0)
}

fn digits(text: &str) -> (&str, &str) {
    let end = text
        .find(|character: char| !character.is_ascii_digit())
        .unwrap_or(text.len());

    text.split_at(end)
}

fn named<'a>(object: Option<&'a Value>, key: &str) -> Option<&'a str> {
    object?.get(key)?.as_str().filter(|name| !name.is_empty())
}

fn display_name(message: &Value) -> &str {
    let author = message.get("author");

    named(message.get("member"), "nick")
        .or_else(|| named(author, "global_name"))
        .or_else(|| named(author, "username"))
        .unwrap_or("Unknown user")
}

fn truncated(text: &str, limit: usize) -> String {
    match text.char_indices().nth(limit) {
        Some((cut, _)) => format!("{}…", &text[..cut]),
        None => text.to_owned(),
    }
}

fn is_image(attachment: &Value) -> bool {
    let typed = attachment
        .get("content_type")
        .and_then(Value::as_str)
        .is_some_and(|kind| kind.starts_with("image/"));
    let named = attachment
        .get("filename")
        .and_then(Value::as_str)
        .and_then(|name| name.rsplit_once('.'))
        .is_some_and(|(_, extension)| {
            IMAGE_EXTENSIONS
                .iter()
                .any(|known| extension.eq_ignore_ascii_case(known))
        });

    typed || named
}

fn attachments(message: &Value) -> &[Value] {
    message
        .get("attachments")
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}

fn description(message: &Value, limit: usize) -> String {
    let content = message
        .get("content")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim();
    let embedded = message
        .get("embeds")
        .and_then(Value::as_array)
        .and_then(|embeds| embeds.first())
        .and_then(|embed| {
            embed
                .get("description")
                .or_else(|| embed.get("title"))
                .and_then(Value::as_str)
        })
        .unwrap_or_default();
    let names: Vec<&str> = attachments(message)
        .iter()
        .filter_map(|attachment| attachment.get("filename").and_then(Value::as_str))
        .collect();

    let mut lines = Vec::new();

    match (content.is_empty(), embedded.is_empty()) {
        (false, _) => lines.push(truncated(content, limit)),
        (true, false) => lines.push(truncated(embedded, limit)),
        (true, true) => {}
    }

    if !names.is_empty() {
        lines.push(format!("-# Attachments: {}", names.join(", ")));
    }

    lines.join("\n")
}

impl MessageLinkEmbeds {
    pub fn new(surface: &Surface) -> Self {
        let canonical = surface.links.canonical.to_ascii_lowercase();
        let hosts = std::iter::once(canonical.clone())
            .chain(
                surface
                    .links
                    .aliases
                    .iter()
                    .map(|alias| alias.to_ascii_lowercase()),
            )
            .collect();

        Self {
            media: surface.media.clone(),
            canonical,
            hosts,
            in_history: true,
            ignored: HashSet::new(),
            only_listed: false,
            compact: false,
            linking: Waiting::new(REMEMBERED),
            previews: Lookups::new(REMEMBERED),
            effects: Vec::new(),
        }
    }

    fn link_at(&self, candidate: &str) -> Option<Link> {
        let scheme = SCHEMES.iter().find(|scheme| {
            candidate
                .get(..scheme.len())
                .is_some_and(|start| start.eq_ignore_ascii_case(scheme))
        })?;
        let after_scheme = &candidate[scheme.len()..];
        let host_end = after_scheme.find('/')?;

        let host = after_scheme[..host_end].to_ascii_lowercase();
        let path = after_scheme[host_end..].strip_prefix(CHANNELS_PATH)?;

        if !self.hosts.contains(&host) {
            return None;
        }

        let (guild, path) = match path.strip_prefix(DIRECT_MESSAGES) {
            Some(rest) => (None, rest),

            None => {
                let (guild, rest) = digits(path);

                (Some(guild.parse().ok()?), rest)
            }
        };
        let (channel, path) = digits(path.strip_prefix('/')?);
        let (message, _) = digits(path.strip_prefix('/')?);

        Some(Link {
            guild,
            channel: channel.parse().ok()?,
            message: message.parse().ok()?,
        })
    }

    fn links(&self, content: &str) -> Vec<Link> {
        let mut links: Vec<Link> = Vec::new();

        for (start, _) in content.match_indices("http") {
            if content[..start].ends_with(SUPPRESSED_LINK_OPENER) {
                continue;
            }

            let Some(link) = self.link_at(&content[start..]) else {
                continue;
            };

            let ignored = !self.only_listed
                && [link.guild, Some(link.channel)]
                    .into_iter()
                    .flatten()
                    .any(|id| self.ignored.contains(&id));

            if !ignored && !links.iter().any(|known| known.message == link.message) {
                links.push(link);
            }

            if links.len() == MAX_LINKS_PER_MESSAGE {
                break;
            }
        }

        links
    }

    fn keeps_out(&self, message: &Value, links: &mut Vec<Link>) {
        if !self.only_listed {
            if self.is_listed(message) {
                links.clear();
            }

            return;
        }

        if !self.is_listed(message) {
            links.retain(|link| {
                [link.guild, Some(link.channel)]
                    .into_iter()
                    .flatten()
                    .any(|id| self.ignored.contains(&id))
            });
        }
    }

    fn is_listed(&self, message: &Value) -> bool {
        ["channel_id", "guild_id"]
            .into_iter()
            .filter_map(|key| Snowflake::field(message, key))
            .chain(
                message
                    .get("author")
                    .and_then(|author| Snowflake::field(author, "id")),
            )
            .any(|id| self.ignored.contains(&id))
    }

    fn observe(&mut self, session: &Session, message: &Value) -> Option<Snowflake> {
        let id = Snowflake::field(message, "id")?;

        let Some(content) = message.get("content").and_then(Value::as_str) else {
            let linking = self.linking.get_mut(id)?;

            if let (Some(stored), Some(update)) =
                (linking.message.as_object_mut(), message.as_object())
            {
                for (key, value) in update {
                    stored.insert(key.clone(), value.clone());
                }
            }

            return Some(id);
        };

        let mut links = self.links(content);

        self.keeps_out(message, &mut links);

        if links.is_empty() {
            self.linking.remove(id);
            return None;
        }

        let mut stored = message.clone();

        if stored.get("guild_id").is_none()
            && let Some(guild) = Snowflake::field(message, "channel_id")
                .and_then(|channel| session.guild_of_channel(channel))
        {
            stored["guild_id"] = guild.json();
        }

        self.linking.insert(id, stored, links);

        Some(id)
    }

    fn decorate(&self, id: Snowflake, message: &mut Value) {
        let Some(linking) = self.linking.get(id) else {
            return;
        };
        let previews = previews_for(&self.previews, &linking.about);

        if previews.is_empty() || message.get("embeds").is_none() || suppressed(&linking.message) {
            return;
        }

        if let Some(embeds) = message.get_mut("embeds").and_then(Value::as_array_mut) {
            embeds.extend(previews);
        }
    }

    fn request(&mut self, id: Snowflake, budget: &mut usize, now: Timestamp) -> Vec<Fetch> {
        let Some(linking) = self
            .linking
            .get(id)
            .filter(|linking| !suppressed(&linking.message))
        else {
            return Vec::new();
        };
        let mut fetches = Vec::new();

        for link in &linking.about {
            if self.previews.ask_about(link.message, *link, now, budget) {
                fetches.push(link.fetch());
            }
        }

        fetches
    }

    fn preview(&self, link: &Link, message: &Value) -> Value {
        let url = link.url(&self.canonical);
        let mut author = json!({ "name": display_name(message), "url": url });

        if let Some(user) = message.get("author")
            && let Some(id) = Snowflake::field(user, "id")
        {
            let icon = avatar::user_avatar(&self.media, user, id, AVATAR_SIZE);

            author["icon_url"] = json!(icon);
            author["proxy_icon_url"] = json!(icon);
        }

        if self.compact {
            return json!({
                "type": "rich",
                "url": url,
                "author": { "name": display_name(message), "url": url },
                "description": description(message, COMPACT_LIMIT),
            });
        }

        let mut preview = json!({
            "type": "rich",
            "url": url,
            "author": author,
            "description": description(message, DESCRIPTION_LIMIT),
        });

        if let Some(timestamp) = message.get("timestamp") {
            preview["timestamp"] = timestamp.clone();
        }

        if let Some(image) = attachments(message).iter().find(|item| is_image(item)) {
            let mut shown = json!({});

            for key in ["url", "proxy_url", "width", "height"] {
                if let Some(value) = image.get(key) {
                    shown[key] = value.clone();
                }
            }

            preview["image"] = shown;
        }

        preview
    }

    fn resolve(&mut self, fetched: &Fetched) -> Option<Snowflake> {
        let wanted: Snowflake = fetched.fetch.tag.parse().ok()?;
        let link = *self.previews.asked(&wanted)?;
        let page = match self.previews.settle(&wanted, fetched) {
            Settled::Retry => return None,
            Settled::Found(page) => Some(page),
            Settled::Refused => None,
        };

        let linked = page
            .and_then(|page| {
                page.as_array()?
                    .iter()
                    .find(|message| Snowflake::field(message, "id") == Some(wanted))
                    .cloned()
            })
            .filter(|message| self.only_listed || !self.is_listed(message));

        let preview = linked.map(|message| self.preview(&link, &message));
        let shown = preview.is_some();

        self.previews.remember(wanted, preview);

        shown.then_some(wanted)
    }
}

impl Plugin for MessageLinkEmbeds {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn configure(&mut self, settings: &PluginSettings) {
        self.in_history = settings.bool("in_history");

        let ignored: HashSet<Snowflake> = settings
            .text(IGNORED_IDS)
            .split(',')
            .filter_map(|id| id.trim().parse().ok())
            .collect();

        let only_listed = settings.text(LIST_MODE) == ONLY;
        let compact = settings.text(STYLE) == COMPACT;

        if ignored != self.ignored || only_listed != self.only_listed || compact != self.compact {
            self.ignored = ignored;
            self.only_listed = only_listed;
            self.compact = compact;
            self.linking.clear();
            self.previews.clear();
        }
    }

    fn take_effects(&mut self) -> Vec<Effect> {
        std::mem::take(&mut self.effects)
    }

    fn wants_dispatch(&self, name: &str) -> bool {
        matches!(name, "MESSAGE_CREATE" | "MESSAGE_UPDATE")
    }

    fn on_dispatch(&mut self, context: HookContext<'_>, event: &mut Dispatch) -> DispatchFlow {
        if let Some(id) = self.observe(context.session, &event.data) {
            let mut budget = MAX_LINKS_PER_MESSAGE;

            self.decorate(id, &mut event.data);

            let fetches = self.request(id, &mut budget, context.now);

            background::queue(&mut self.effects, fetches);
        }

        DispatchFlow::Forward
    }

    fn wants_response(&self, head: &RequestHead) -> bool {
        self.in_history && routes::is_message_list(head)
    }

    fn on_response(
        &mut self,
        context: HookContext<'_>,
        _head: &RequestHead,
        response: &mut RestResponse,
    ) {
        let Some(Value::Array(page)) = response.body.as_mut() else {
            return;
        };
        let mut budget = MAX_FETCHES_PER_PAGE;
        let mut fetches = Vec::new();

        for message in page {
            if let Some(id) = self.observe(context.session, message) {
                self.decorate(id, message);
                fetches.extend(self.request(id, &mut budget, context.now));
            }
        }

        background::queue(&mut self.effects, fetches);
    }

    fn on_background_fetched(
        &mut self,
        _context: HookContext<'_>,
        fetched: &[Fetched],
    ) -> Vec<Dispatch> {
        let shown: HashSet<Snowflake> = fetched
            .iter()
            .filter_map(|item| self.resolve(item))
            .collect();

        self.linking.updates(|linking| {
            let links_shown = linking
                .about
                .iter()
                .any(|link| shown.contains(&link.message));

            if suppressed(&linking.message) || !links_shown {
                return None;
            }

            let mut message = linking.message.clone();

            let mut embeds = message
                .get("embeds")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();

            embeds.extend(previews_for(&self.previews, &linking.about));
            message["embeds"] = Value::Array(embeds);

            Some(message)
        })
    }
}

#[cfg(test)]
mod tests {
    use vibecord_plugin_api::{FetchError, FetchResponse, FetchTarget};

    use super::*;
    use crate::testing::{NOW, Queued, configured, context, fetches, head};

    const LINKED: &str = "https://discord.com/channels/10/20/30";

    fn plugin() -> MessageLinkEmbeds {
        configured(MessageLinkEmbeds::new(&Surface::default()), json!({}))
    }

    fn create(id: u64, content: &str) -> Dispatch {
        Dispatch::new(
            "MESSAGE_CREATE",
            Some(1),
            json!({
                "id": id.to_string(),
                "channel_id": "40",
                "guild_id": "10",
                "author": { "id": "7", "username": "linker" },
                "content": content,
                "embeds": [{ "type": "article", "title": "unfurled" }],
            }),
        )
    }

    fn dispatch(plugin: &mut MessageLinkEmbeds, mut event: Dispatch) -> Dispatch {
        let session = Session::default();

        plugin.on_dispatch(context(&session), &mut event);

        event
    }

    fn answered(fetch: Fetch, status: u16, body: Value) -> Fetched {
        Fetched {
            fetch,
            result: Ok(FetchResponse {
                status,
                content_type: Some("application/json".into()),
                body: body.to_string().into_bytes(),
            }),
        }
    }

    fn linked_page() -> Value {
        json!([{
            "id": "30",
            "channel_id": "20",
            "timestamp": "2026-12-01T10:00:00.000000+00:00",
            "author": { "id": "8", "username": "poster", "global_name": "Poster", "avatar": "abc" },
            "member": { "nick": "Posty" },
            "content": "the original words",
            "attachments": [
                { "filename": "notes.txt", "url": "https://cdn.discordapp.com/attachments/1/2/notes.txt" },
                { "filename": "cat.png", "url": "https://cdn.discordapp.com/attachments/1/2/cat.png", "proxy_url": "https://media.discordapp.net/attachments/1/2/cat.png", "width": 64, "height": 48 },
            ],
        }])
    }

    fn fetches_in(effects: &[Effect]) -> usize {
        Queued::of(effects.to_vec()).fetches.len()
    }

    fn background(plugin: &mut MessageLinkEmbeds, fetched: &[Fetched]) -> Vec<Dispatch> {
        let session = Session::default();

        plugin.on_background_fetched(context(&session), fetched)
    }

    #[test]
    fn links_are_found_on_every_discord_host_but_not_when_suppressed() {
        let plugin = plugin();

        let links = plugin.links(
            "see https://PTB.discord.com/channels/@me/2/3, <https://discord.com/channels/1/2/4> and \
             https://discordapp.com/channels/1/2/5?x and https://example.com/channels/1/2/6 \
             https://discord.com/channels/1/2/3",
        );

        assert_eq!(
            links,
            vec![
                Link {
                    guild: None,
                    channel: Snowflake(2),
                    message: Snowflake(3),
                },
                Link {
                    guild: Some(Snowflake(1)),
                    channel: Snowflake(2),
                    message: Snowflake(5),
                },
            ]
        );
    }

    #[test]
    fn a_link_is_fetched_once_and_answered_with_a_preview_update() {
        let mut plugin = plugin();

        let created = dispatch(&mut plugin, create(50, &format!("look {LINKED}")));
        let requested = fetches(&mut plugin);

        assert_eq!(created, create(50, &format!("look {LINKED}")));
        assert_eq!(requested.len(), 1);
        assert_eq!(
            requested[0].target,
            FetchTarget::Discord {
                route: "/channels/20/messages?around=30&limit=1".into()
            }
        );

        dispatch(&mut plugin, create(51, LINKED));

        assert!(fetches(&mut plugin).is_empty());

        let pushed = background(
            &mut plugin,
            &[answered(requested[0].clone(), 200, linked_page())],
        );

        assert_eq!(pushed.len(), 2);
        assert_eq!(pushed[0].name, "MESSAGE_UPDATE");
        assert_eq!(pushed[0].data["id"], json!("50"));
        assert_eq!(pushed[0].data["content"], json!(format!("look {LINKED}")));
        assert_eq!(pushed[1].data["id"], json!("51"));

        let embeds = &pushed[0].data["embeds"];

        assert_eq!(embeds[0]["title"], json!("unfurled"));
        assert_eq!(embeds[1]["url"], json!(LINKED));
        assert_eq!(embeds[1]["author"]["name"], json!("Posty"));
        assert_eq!(
            embeds[1]["author"]["icon_url"],
            json!("https://cdn.discordapp.com/avatars/8/abc.png?size=64")
        );
        assert_eq!(
            embeds[1]["description"],
            json!("the original words\n-# Attachments: notes.txt, cat.png")
        );
        assert_eq!(embeds[1]["image"]["width"], json!(64));
        assert_eq!(
            embeds[1]["timestamp"],
            json!("2026-12-01T10:00:00.000000+00:00")
        );
    }

    #[test]
    fn a_known_preview_is_added_to_later_events_without_fetching() {
        let mut plugin = plugin();

        dispatch(&mut plugin, create(50, LINKED));

        let requested = fetches(&mut plugin);

        background(
            &mut plugin,
            &[answered(requested[0].clone(), 200, linked_page())],
        );

        let unfurled = dispatch(
            &mut plugin,
            Dispatch::new(
                "MESSAGE_UPDATE",
                Some(2),
                json!({ "id": "50", "channel_id": "40", "embeds": [] }),
            ),
        );
        let again = dispatch(&mut plugin, create(52, &format!("again {LINKED}")));

        assert_eq!(unfurled.data["embeds"][0]["author"]["name"], json!("Posty"));
        assert_eq!(again.data["embeds"][1]["author"]["name"], json!("Posty"));
        assert!(fetches(&mut plugin).is_empty());
    }

    #[test]
    fn messages_with_suppressed_embeds_get_no_preview() {
        let mut plugin = plugin();

        dispatch(&mut plugin, create(50, LINKED));

        let requested = fetches(&mut plugin);
        let hidden = dispatch(
            &mut plugin,
            Dispatch::new(
                "MESSAGE_UPDATE",
                Some(2),
                json!({ "id": "50", "channel_id": "40", "flags": 4, "embeds": [] }),
            ),
        );
        let pushed = background(
            &mut plugin,
            &[answered(requested[0].clone(), 200, linked_page())],
        );

        let mut suppressed = create(51, LINKED);

        suppressed.data["flags"] = json!(4);

        let later = dispatch(&mut plugin, suppressed);

        assert_eq!(hidden.data["embeds"], json!([]));
        assert!(pushed.is_empty());
        assert_eq!(later.data["embeds"].as_array().map(Vec::len), Some(1));
        assert!(fetches(&mut plugin).is_empty());
    }

    #[test]
    fn a_request_left_unanswered_is_made_again_after_a_minute() {
        let mut plugin = plugin();
        let mut budget = 10;
        let later = Timestamp {
            unix_millis: NOW.unix_millis + 61_000,
        };

        dispatch(&mut plugin, create(50, LINKED));

        assert_eq!(fetches(&mut plugin).len(), 1);
        assert!(plugin.request(Snowflake(50), &mut budget, NOW).is_empty());
        assert_eq!(plugin.request(Snowflake(50), &mut budget, later).len(), 1);
    }

    #[test]
    fn refusals_are_remembered_and_transient_failures_retried() {
        let mut plugin = plugin();

        dispatch(&mut plugin, create(50, LINKED));

        let first = fetches(&mut plugin).remove(0);

        assert!(background(&mut plugin, &[answered(first.clone(), 429, json!({}))]).is_empty());

        dispatch(&mut plugin, create(51, LINKED));

        let second = fetches(&mut plugin).remove(0);
        let offline = Fetched {
            fetch: second,
            result: Err(FetchError::NoDiscordSession),
        };

        assert!(background(&mut plugin, &[offline]).is_empty());

        dispatch(&mut plugin, create(52, LINKED));

        let third = fetches(&mut plugin).remove(0);

        assert!(background(&mut plugin, &[answered(third, 403, json!({}))]).is_empty());

        dispatch(&mut plugin, create(53, LINKED));

        assert!(fetches(&mut plugin).is_empty());
    }

    #[test]
    fn loaded_pages_are_previewed_within_a_budget() {
        let mut plugin = plugin();
        let session = Session::default();

        let content: Vec<String> = (100..115)
            .map(|message| format!("https://discord.com/channels/10/20/{message}"))
            .collect();
        let mut response = RestResponse {
            status: 200,
            body: Some(Value::Array(
                content
                    .chunks(3)
                    .enumerate()
                    .map(|(index, links)| {
                        json!({ "id": (60 + index).to_string(), "channel_id": "40", "content": links.join(" "), "embeds": [] })
                    })
                    .collect(),
            )),
        };
        let page = head(Method::GET, "/api/v9/channels/40/messages");

        assert!(plugin.wants_response(&page));

        plugin.on_response(context(&session), &page, &mut response);

        let effects = plugin.take_effects();

        assert_eq!(effects.len(), 2);
        assert_eq!(fetches_in(&effects), MAX_FETCHES_PER_PAGE);
        assert!(
            !configured(
                MessageLinkEmbeds::new(&Surface::default()),
                json!({ "in_history": false })
            )
            .wants_response(&page)
        );
    }

    #[test]
    fn ignored_servers_channels_and_authors_are_not_previewed() {
        let mut plugin = configured(
            MessageLinkEmbeds::new(&Surface::default()),
            json!({ "ignored_ids": "99, 8" }),
        );

        dispatch(
            &mut plugin,
            create(50, "https://discord.com/channels/99/20/30"),
        );

        assert!(fetches(&mut plugin).is_empty());

        dispatch(&mut plugin, create(51, LINKED));

        let requested = fetches(&mut plugin).remove(0);

        assert!(background(&mut plugin, &[answered(requested, 200, linked_page())]).is_empty());
    }

    fn previewed(overrides: Value) -> Option<Value> {
        let mut plugin = configured(MessageLinkEmbeds::new(&Surface::default()), overrides);

        dispatch(&mut plugin, create(1, LINKED));

        let fetches = fetches(&mut plugin);
        let fetch = fetches.into_iter().next()?;

        background(&mut plugin, &[answered(fetch, 200, linked_page())])
            .first()
            .and_then(|update| update.data["embeds"].as_array()?.last().cloned())
    }

    #[test]
    fn the_list_can_name_the_only_links_previewed() {
        assert!(previewed(json!({ "ignored_ids": "20" })).is_none());
        assert!(previewed(json!({ "list_mode": "only", "ignored_ids": "20" })).is_some());
        assert!(previewed(json!({ "list_mode": "only", "ignored_ids": "5" })).is_none());
        assert!(previewed(json!({ "list_mode": "only" })).is_none());
    }

    #[test]
    fn a_compact_preview_drops_the_icon_and_time() {
        let full = previewed(json!({})).unwrap();
        let compact = previewed(json!({ "style": "compact" })).unwrap();

        assert!(full.get("timestamp").is_some());
        assert!(full["author"].get("icon_url").is_some());
        assert!(compact.get("timestamp").is_none());
        assert!(compact["author"].get("icon_url").is_none());
    }
}
