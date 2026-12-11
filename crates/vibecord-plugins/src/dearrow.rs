use std::collections::{HashMap, HashSet};

use http::Method;
use serde_json::{Value, json};
use vibecord_plugin_api::{
    Dispatch, DispatchFlow, Effect, Fetch, Fetched, HookContext, Plugin, PluginMeta,
    PluginSettings, RequestHead, RestResponse, SettingKind, SettingSpec, Snowflake, Timestamp,
};

use crate::{background, bounded::Bounded, encoding::percent_encode, routes};

const DEFAULT_BRANDING_URL: &str = "https://sponsor.ajay.app/api/branding";
const DEFAULT_THUMBNAIL_URL: &str = "https://dearrow-thumb.ajay.app/api/v1/getThumbnail";
const EMBED_PLAYER_PREFIX: &str = "https://www.youtube.com/embed/";
const WATCH_HOSTS: &[&str] = &["youtube.com", "www.youtube.com", "m.youtube.com"];
const SHORT_HOST: &str = "youtu.be";
const VIDEO_ID_LENGTH: usize = 11;
const NO_FORMATTING_MARKER: char = '>';
const MAX_FETCHES_PER_MESSAGE: usize = 5;
const MAX_FETCHES_PER_PAGE: usize = 10;
const REMEMBERED_MESSAGES: usize = 500;
const REMEMBERED_VIDEOS: usize = 2000;

static META: PluginMeta = PluginMeta {
    id: "dearrow",
    name: "DeArrow",
    description: "Replaces clickbait titles and thumbnails of YouTube embeds with the ones DeArrow's users chose. Each video id is sent to DeArrow (sponsor.ajay.app, dearrow-thumb.ajay.app).",
    authors: &["vibecord"],
    enabled_by_default: false,
    message_commands: &[],
    chat_commands: &[],
    settings: &[
        SettingSpec {
            key: "replace",
            description: "What to replace.",
            kind: SettingKind::Choice {
                default: "everything",
                options: &["everything", "titles", "thumbnails"],
            },
        },
        SettingSpec {
            key: "in_history",
            description: "Also replace them in older messages Discord loads when you scroll.",
            kind: SettingKind::Bool { default: true },
        },
        SettingSpec {
            key: "branding_url",
            description: "DeArrow's branding API.",
            kind: SettingKind::Text {
                default: DEFAULT_BRANDING_URL,
            },
        },
        SettingSpec {
            key: "thumbnail_url",
            description: "DeArrow's thumbnail service.",
            kind: SettingKind::Text {
                default: DEFAULT_THUMBNAIL_URL,
            },
        },
    ],
};

#[derive(Clone, Debug, PartialEq)]
struct Branding {
    title: Option<String>,
    thumbnail: Option<String>,
}

pub struct Dearrow {
    titles: bool,
    thumbnails: bool,
    in_history: bool,
    branding_url: String,
    thumbnail_url: String,
    messages: Bounded<Snowflake, Value>,
    brandings: Bounded<String, Option<Branding>>,
    requested: HashMap<String, Timestamp>,
    effects: Vec<Effect>,
}

impl Default for Dearrow {
    fn default() -> Self {
        Self {
            titles: true,
            thumbnails: true,
            in_history: true,
            branding_url: DEFAULT_BRANDING_URL.to_owned(),
            thumbnail_url: DEFAULT_THUMBNAIL_URL.to_owned(),
            messages: Bounded::new(REMEMBERED_MESSAGES),
            brandings: Bounded::new(REMEMBERED_VIDEOS),
            requested: HashMap::new(),
            effects: Vec::new(),
        }
    }
}

fn valid_id(candidate: &str) -> Option<String> {
    let id = candidate.get(..VIDEO_ID_LENGTH)?;
    let ends = candidate[VIDEO_ID_LENGTH..]
        .chars()
        .next()
        .is_none_or(|next| !next.is_ascii_alphanumeric() && next != '_' && next != '-');
    let well_formed = id
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-');

    (ends && well_formed).then(|| id.to_owned())
}

fn id_from_page(url: &str) -> Option<String> {
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))?;
    let (host, path) = rest.split_once('/')?;
    let host = host.to_ascii_lowercase();

    if host == SHORT_HOST {
        return valid_id(path);
    }

    if !WATCH_HOSTS.contains(&host.as_str()) {
        return None;
    }

    if let Some(short) = path.strip_prefix("shorts/") {
        return valid_id(short);
    }

    let query = path.strip_prefix("watch?")?;

    query
        .split('&')
        .find_map(|pair| pair.strip_prefix("v="))
        .and_then(valid_id)
}

fn video_id(embed: &Value) -> Option<String> {
    let player = embed
        .get("video")
        .and_then(|video| video.get("url"))
        .and_then(Value::as_str)
        .and_then(|url| url.strip_prefix(EMBED_PLAYER_PREFIX))
        .and_then(valid_id);

    player.or_else(|| {
        embed
            .get("url")
            .and_then(Value::as_str)
            .and_then(id_from_page)
    })
}

fn video_ids(message: &Value) -> Vec<String> {
    let mut ids: Vec<String> = Vec::new();

    for id in message
        .get("embeds")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(video_id)
    {
        if !ids.contains(&id) {
            ids.push(id);
        }
    }

    ids
}

fn unmarked(title: &str) -> String {
    let mut output = String::with_capacity(title.len());
    let mut previous: Option<char> = None;
    let mut characters = title.chars().peekable();

    while let Some(character) = characters.next() {
        let starts_word = previous.is_none_or(char::is_whitespace);
        let marks_next = characters.peek().is_some_and(|next| !next.is_whitespace());

        if !(character == NO_FORMATTING_MARKER && starts_word && marks_next) {
            output.push(character);
        }

        previous = Some(character);
    }

    output
}

fn first_voted(branding: &Value, key: &str) -> Option<Value> {
    let first = branding.get(key)?.as_array()?.first()?;
    let votes = first.get("votes").and_then(Value::as_i64)?;

    (votes >= 0).then(|| first.clone())
}

impl Dearrow {
    fn branding(&self, id: &str, answer: &Value) -> Branding {
        let title = first_voted(answer, "titles")
            .and_then(|title| title.get("title")?.as_str().map(unmarked))
            .filter(|title| !title.is_empty());
        let thumbnail = first_voted(answer, "thumbnails")
            .filter(|thumbnail| thumbnail.get("original") != Some(&json!(true)))
            .and_then(|thumbnail| {
                thumbnail
                    .get("timestamp")
                    .filter(|time| time.is_number())
                    .cloned()
            })
            .map(|time| format!("{}?videoID={id}&time={time}", self.thumbnail_url));

        Branding { title, thumbnail }
    }

    fn apply(&self, message: &mut Value) -> bool {
        let Some(embeds) = message.get_mut("embeds").and_then(Value::as_array_mut) else {
            return false;
        };
        let mut changed = false;

        for embed in embeds {
            let Some(Some(branding)) = video_id(embed).and_then(|id| self.brandings.get(&id))
            else {
                continue;
            };

            if self.titles
                && let Some(title) = &branding.title
            {
                embed["title"] = json!(title);
                changed = true;
            }

            if self.thumbnails
                && let Some(thumbnail) = &branding.thumbnail
            {
                let mut shown = embed.get("thumbnail").cloned().unwrap_or_else(|| json!({}));

                shown["url"] = json!(thumbnail);
                shown["proxy_url"] = json!(thumbnail);
                embed["thumbnail"] = shown;
                changed = true;
            }
        }

        changed
    }

    fn observe(&mut self, message: &mut Value, budget: &mut usize, now: Timestamp) -> Vec<Fetch> {
        let Some(id) = Snowflake::field(message, "id") else {
            return Vec::new();
        };

        if message.get("embeds").is_none() {
            return Vec::new();
        }

        let videos = video_ids(message);

        if videos.is_empty() {
            self.messages.remove(&id);
            return Vec::new();
        }

        let mut stored = message.clone();

        if let Some(known) = self.messages.get(&id)
            && let (Some(stored), Some(known)) = (stored.as_object_mut(), known.as_object())
        {
            for (key, value) in known {
                stored.entry(key.clone()).or_insert_with(|| value.clone());
            }
        }

        self.messages.insert(id, stored);
        self.apply(message);

        let mut fetches = Vec::new();

        for video in videos {
            if *budget == 0 {
                break;
            }

            let waiting = self
                .requested
                .get(&video)
                .is_some_and(|since| background::in_flight(*since, now));

            if !self.brandings.contains(&video) && !waiting {
                self.requested.insert(video.clone(), now);
                fetches.push(
                    Fetch::web(
                        Method::GET,
                        format!("{}?videoID={}", self.branding_url, percent_encode(&video)),
                    )
                    .tagged(video),
                );
                *budget -= 1;
            }
        }

        fetches
    }

    fn resolve(&mut self, fetched: &Fetched) -> Option<String> {
        let video = fetched.fetch.tag.clone();

        if self.requested.remove(&video).is_none() || background::retry_later(fetched) {
            return None;
        }

        let branding = fetched
            .response()
            .filter(|response| response.is_success())
            .and_then(|response| response.json())
            .map(|answer| self.branding(&video, &answer))
            .filter(|branding| branding.title.is_some() || branding.thumbnail.is_some());
        let found = branding.is_some();

        self.brandings.insert(video.clone(), branding);

        found.then_some(video)
    }
}

impl Plugin for Dearrow {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn configure(&mut self, settings: &PluginSettings) {
        let replace = settings.text("replace");

        self.titles = replace != "thumbnails";
        self.thumbnails = replace != "titles";
        self.in_history = settings.bool("in_history");
        self.branding_url = settings.text("branding_url").trim().to_owned();
        self.thumbnail_url = settings.text("thumbnail_url").trim().to_owned();
    }

    fn take_effects(&mut self) -> Vec<Effect> {
        std::mem::take(&mut self.effects)
    }

    fn wants_dispatch(&self, name: &str) -> bool {
        matches!(name, "MESSAGE_CREATE" | "MESSAGE_UPDATE")
    }

    fn on_dispatch(&mut self, context: HookContext<'_>, event: &mut Dispatch) -> DispatchFlow {
        let mut budget = MAX_FETCHES_PER_MESSAGE;

        let fetches = self.observe(&mut event.data, &mut budget, context.now);

        background::queue(&mut self.effects, fetches);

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
            fetches.extend(self.observe(message, &mut budget, context.now));
        }

        background::queue(&mut self.effects, fetches);
    }

    fn on_background_fetched(
        &mut self,
        _context: HookContext<'_>,
        fetched: &[Fetched],
    ) -> Vec<Dispatch> {
        let found: HashSet<String> = fetched
            .iter()
            .filter_map(|item| self.resolve(item))
            .collect();

        if found.is_empty() {
            return Vec::new();
        }

        self.messages
            .values()
            .filter(|message| video_ids(message).iter().any(|id| found.contains(id)))
            .filter_map(|message| {
                let mut updated = message.clone();

                self.apply(&mut updated)
                    .then(|| Dispatch::new("MESSAGE_UPDATE", None, updated))
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use vibecord_plugin_api::{FetchResponse, FetchTarget, Session};

    use super::*;
    use crate::testing::{configured, context, head};

    const VIDEO: &str = "dQw4w9WgXcQ";

    fn youtube_embed() -> Value {
        json!({
            "type": "video",
            "url": format!("https://www.youtube.com/watch?v={VIDEO}"),
            "title": "YOU WON'T BELIEVE THIS",
            "provider": { "name": "YouTube" },
            "thumbnail": { "url": "https://i.ytimg.com/vi/x/hq.jpg", "proxy_url": "https://images-ext-1.discordapp.net/x", "width": 480, "height": 360 },
            "video": { "url": format!("https://www.youtube.com/embed/{VIDEO}"), "width": 1280, "height": 720 },
        })
    }

    fn create(id: u64) -> Dispatch {
        Dispatch::new(
            "MESSAGE_CREATE",
            Some(1),
            json!({ "id": id.to_string(), "channel_id": "40", "content": "watch", "embeds": [youtube_embed()] }),
        )
    }

    fn dispatch(plugin: &mut Dearrow, mut event: Dispatch) -> Dispatch {
        let session = Session::default();

        plugin.on_dispatch(context(&session), &mut event);

        event
    }

    fn fetches(plugin: &mut Dearrow) -> Vec<Fetch> {
        plugin
            .take_effects()
            .into_iter()
            .flat_map(|effect| match effect {
                Effect::Fetch(fetches) => fetches,
                Effect::Notify(_) | Effect::Save(_) | Effect::Gateway(_) => Vec::new(),
            })
            .collect()
    }

    fn answered(fetch: Fetch, status: u16, body: &Value) -> Fetched {
        Fetched {
            fetch,
            result: Ok(FetchResponse {
                status,
                content_type: Some("application/json".into()),
                body: body.to_string().into_bytes(),
            }),
        }
    }

    fn branding() -> Value {
        json!({
            "titles": [{ "title": ">iPhone review, the >honest version", "original": false, "votes": 3, "locked": false }],
            "thumbnails": [{ "timestamp": 42.5, "original": false, "votes": 1, "locked": false }],
            "randomTime": 0.3,
        })
    }

    fn background(plugin: &mut Dearrow, fetched: &[Fetched]) -> Vec<Dispatch> {
        let session = Session::default();

        plugin.on_background_fetched(context(&session), fetched)
    }

    #[test]
    fn video_ids_come_from_the_player_or_the_page_link() {
        let watch =
            json!({ "url": format!("https://m.youtube.com/watch?feature=share&v={VIDEO}") });
        let short = json!({ "url": format!("https://youtu.be/{VIDEO}?t=3") });
        let shorts = json!({ "url": format!("https://www.youtube.com/shorts/{VIDEO}") });
        let elsewhere = json!({ "url": format!("https://example.com/watch?v={VIDEO}") });
        let too_long = json!({ "url": format!("https://youtu.be/{VIDEO}x") });

        assert_eq!(video_id(&youtube_embed()).as_deref(), Some(VIDEO));
        assert_eq!(video_id(&watch).as_deref(), Some(VIDEO));
        assert_eq!(video_id(&short).as_deref(), Some(VIDEO));
        assert_eq!(video_id(&shorts).as_deref(), Some(VIDEO));
        assert_eq!(video_id(&elsewhere), None);
        assert_eq!(video_id(&too_long), None);
    }

    #[test]
    fn markers_before_words_are_dropped() {
        assert_eq!(unmarked(">iPhone and >macOS"), "iPhone and macOS");
        assert_eq!(unmarked("a > b and x>y"), "a > b and x>y");
    }

    #[test]
    fn a_branded_video_is_fetched_once_and_its_embeds_rewritten() {
        let mut plugin = configured(Dearrow::default(), json!({}));

        let created = dispatch(&mut plugin, create(50));
        let requested = fetches(&mut plugin);

        assert_eq!(created, create(50));
        assert_eq!(requested.len(), 1);
        assert_eq!(
            requested[0].target,
            FetchTarget::Web {
                url: format!("{DEFAULT_BRANDING_URL}?videoID={VIDEO}")
            }
        );

        dispatch(&mut plugin, create(51));

        assert!(fetches(&mut plugin).is_empty());

        let pushed = background(
            &mut plugin,
            &[answered(requested[0].clone(), 200, &branding())],
        );
        let embed = &pushed[0].data["embeds"][0];
        let thumbnail = format!("{DEFAULT_THUMBNAIL_URL}?videoID={VIDEO}&time=42.5");

        assert_eq!(pushed.len(), 2);
        assert_eq!(pushed[0].name, "MESSAGE_UPDATE");
        assert_eq!(pushed[0].data["content"], json!("watch"));
        assert_eq!(embed["title"], json!("iPhone review, the honest version"));
        assert_eq!(embed["thumbnail"]["url"], json!(thumbnail));
        assert_eq!(embed["thumbnail"]["proxy_url"], json!(thumbnail));
        assert_eq!(embed["thumbnail"]["width"], json!(480));

        let later = dispatch(&mut plugin, create(52));

        assert_eq!(
            later.data["embeds"][0]["title"],
            json!("iPhone review, the honest version")
        );
        assert!(fetches(&mut plugin).is_empty());
    }

    #[test]
    fn only_the_chosen_parts_with_votes_are_replaced() {
        let mut plugin = configured(Dearrow::default(), json!({ "replace": "titles" }));

        dispatch(&mut plugin, create(50));

        let requested = fetches(&mut plugin).remove(0);
        let pushed = background(&mut plugin, &[answered(requested, 200, &branding())]);

        assert_eq!(
            pushed[0].data["embeds"][0]["thumbnail"],
            youtube_embed()["thumbnail"]
        );

        let mut plugin = configured(Dearrow::default(), json!({}));
        let downvoted = json!({
            "titles": [{ "title": "Nope", "votes": -1 }],
            "thumbnails": [{ "timestamp": 1.0, "original": true, "votes": 2 }],
        });

        dispatch(&mut plugin, create(50));

        let requested = fetches(&mut plugin).remove(0);

        assert!(background(&mut plugin, &[answered(requested, 200, &downvoted)]).is_empty());

        dispatch(&mut plugin, create(51));

        assert!(fetches(&mut plugin).is_empty());
    }

    #[test]
    fn rate_limits_are_retried() {
        let mut plugin = configured(Dearrow::default(), json!({}));

        dispatch(&mut plugin, create(50));

        let requested = fetches(&mut plugin).remove(0);

        assert!(background(&mut plugin, &[answered(requested, 429, &json!({}))]).is_empty());

        dispatch(&mut plugin, create(51));

        assert_eq!(fetches(&mut plugin).len(), 1);
    }

    #[test]
    fn loaded_pages_are_rewritten_too() {
        let mut plugin = configured(Dearrow::default(), json!({}));
        let session = Session::default();
        let page = head(Method::GET, "/api/v9/channels/40/messages");

        dispatch(&mut plugin, create(50));

        let requested = fetches(&mut plugin).remove(0);

        background(&mut plugin, &[answered(requested, 200, &branding())]);

        let mut response = RestResponse {
            status: 200,
            body: Some(json!([create(60).data])),
        };

        plugin.on_response(context(&session), &page, &mut response);

        assert_eq!(
            response.body.unwrap()[0]["embeds"][0]["title"],
            json!("iPhone review, the honest version")
        );
        assert!(
            !configured(Dearrow::default(), json!({ "in_history": false })).wants_response(&page)
        );
    }
}
