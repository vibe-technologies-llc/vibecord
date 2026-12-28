use http::Method;
use serde_json::{Map, Value, json};
use vibecord_plugin_api::{
    Condition, Dispatch, DispatchFlow, Effect, Fetch, FetchTarget, Fetched, GatewayCommand,
    HookContext, Opcode, Options, Plugin, PluginMeta, PluginSettings, SendFlow, SettingSpec,
    Timestamp,
};

use crate::{background, encoding::percent_encode, youtube};

const DEFAULT_SERVICE: &str = "https://ws.audioscrobbler.com/2.0/";
const DEFAULT_LISTENBRAINZ_API: &str = "https://api.listenbrainz.org";
const DEFAULT_LISTENBRAINZ_SITE: &str = "https://listenbrainz.org";
const DEFAULT_COVER_ART: &str = "https://coverartarchive.org";
const LAST_FM: &str = "last-fm";
const LISTENBRAINZ: &str = "listenbrainz";
const COVER_TAG: &str = "cover";
const MBID_LENGTH: usize = 36;
const DEFAULT_APPLICATION: &str = "1108588077900898414";
const TRACKS_TAG: &str = "tracks";
const ART_TAG: &str = "art";
const LOGO_TAG: &str = "logo";
const LAST_FM_LOGO: &str =
    "https://www.last.fm/static/images/lastfm_avatar_twitter.52a5d69a85ac.png";
const LISTENBRAINZ_LOGO: &str = "https://listenbrainz.org/static/img/ListenBrainz_logo_no_text.png";
const HIDE_WITH_OTHER: &str = "hide_with_other_activity";
const STATUS_DISPLAY: &str = "status_display";
const WITHOUT_ART: &str = "without_art";
const SERVICE_LOGO: &str = "service_logo";
const SHOW_ALBUM_COVER: &str = "show_album_cover";
const SHOW_BUTTONS: &str = "show_buttons";
const CUSTOM_STATUS: u64 = 4;
const DISPLAY_OPTIONS: Options = &[
    ("name", "Its name"),
    ("artist", "The artist"),
    ("song", "The song"),
];
const DISPLAY_CODES: [u64; 3] = [0, 1, 2];
const WITHOUT_ART_SHOW: &str = "show";
const WITHOUT_ART_LOGO: &str = "logo";
const WITHOUT_ART_HIDE: &str = "hide";
const GENERATION_MARK: char = '#';
const POLL_MILLIS: i64 = 30_000;
const MAX_FIELD_CHARS: usize = 128;
const MISSING_ART: &str = "2a96cbd8b46e442fc41c2b86b821562f";
const LISTENING: u64 = 2;
const ACTIVITY_TYPES: Options = &[("listening", "Listening to"), ("playing", "Playing")];
const ACTIVITY_CODES: [u64; 2] = [LISTENING, PLAYING];
const WITH_LAST_FM: &[Condition] = &[Condition::Is("service", LAST_FM)];
const WITH_LISTENBRAINZ: &[Condition] = &[Condition::Is("service", LISTENBRAINZ)];
const PLAYING: u64 = 0;
const NAME_FORMATS: Options = &[
    ("status-name", "The status name"),
    ("artist-first", "Artist - Song"),
    ("song-first", "Song - Artist"),
    ("artist", "Artist"),
    ("song", "Song"),
    ("album", "Album"),
];

static META: PluginMeta = PluginMeta {
    id: "music-rich-presence",
    name: "Music Rich Presence",
    description: "Shows what you scrobble to Last.fm or ListenBrainz as your activity. Needs your user name, and for Last.fm an API key of your own (last.fm/api/account/create); they are sent to the service (ws.audioscrobbler.com or api.listenbrainz.org) about every 30 seconds, and ListenBrainz album ids to coverartarchive.org.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[],
    chat_commands: &[],
    settings: &[
        SettingSpec::choice(
            "service",
            "Where your listening is read from.",
            LAST_FM,
            &[(LAST_FM, "Last.fm"), (LISTENBRAINZ, "ListenBrainz")],
        ),
        SettingSpec::text("username", "Your Last.fm or ListenBrainz user name.", ""),
        SettingSpec::text("api_key", "Your Last.fm API key.", "")
            .requires(WITH_LAST_FM)
            .secret(),
        SettingSpec::choice(
            "name_format",
            "What the activity is called.",
            "status-name",
            NAME_FORMATS,
        ),
        SettingSpec::text("status_name", "The activity's name.", "some music")
            .requires(&[Condition::Is("name_format", "status-name")]),
        SettingSpec::choice(
            "activity_type",
            "How the activity is shown.",
            "listening",
            ACTIVITY_TYPES,
        ),
        SettingSpec::choice(
            STATUS_DISPLAY,
            "What the member list shows as your activity.",
            "name",
            DISPLAY_OPTIONS,
        ),
        SettingSpec::bool(SHOW_ALBUM_COVER, "Show the album cover.", true),
        SettingSpec::choice(
            WITHOUT_ART,
            "What to do when there is no cover to show.",
            WITHOUT_ART_SHOW,
            &[
                (WITHOUT_ART_SHOW, "Show it without a picture"),
                (WITHOUT_ART_LOGO, "Use the service's logo"),
                (WITHOUT_ART_HIDE, "Hide the activity"),
            ],
        ),
        SettingSpec::bool(
            SERVICE_LOGO,
            "Show the service's logo as the small picture.",
            false,
        ),
        SettingSpec::bool(SHOW_BUTTONS, "Add the buttons below to the activity.", true),
        SettingSpec::bool(
            "share_song",
            "Add a button to the song's page on the service.",
            true,
        )
        .requires(&[Condition::On(SHOW_BUTTONS)]),
        SettingSpec::bool(
            "share_username",
            "Add a button to your profile on the service.",
            false,
        )
        .requires(&[Condition::On(SHOW_BUTTONS)]),
        SettingSpec::bool(
            "hide_with_spotify",
            "Hide it while Spotify shows as your activity.",
            true,
        ),
        SettingSpec::bool("hide_with_game", "Hide it while you play a game.", false),
        SettingSpec::bool(
            HIDE_WITH_OTHER,
            "Hide it while any other activity shows (your custom status does not count).",
            false,
        ),
        SettingSpec::text(
            "application_id",
            "The Discord application the activity belongs to (Vencord's music application by default).",
            DEFAULT_APPLICATION,
        ),
        SettingSpec::text("service_url", "Last.fm's API.", DEFAULT_SERVICE).requires(WITH_LAST_FM),
        SettingSpec::text(
            "listenbrainz_url",
            "The ListenBrainz API, or a compatible instance's.",
            DEFAULT_LISTENBRAINZ_API,
        )
        .requires(WITH_LISTENBRAINZ),
        SettingSpec::text(
            "listenbrainz_site",
            "The ListenBrainz site that song and profile links point to.",
            DEFAULT_LISTENBRAINZ_SITE,
        )
        .requires(WITH_LISTENBRAINZ),
        SettingSpec::text(
            "cover_art_url",
            "The Cover Art Archive, asked for ListenBrainz album covers.",
            DEFAULT_COVER_ART,
        )
        .requires(WITH_LISTENBRAINZ),
    ],
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Service {
    #[default]
    LastFm,
    ListenBrainz,
}

#[derive(Clone, Debug, PartialEq)]
struct Track {
    name: String,
    artist: String,
    album: String,
    url: String,
    image: Option<String>,
    covers: Vec<String>,
}

#[derive(Default)]
struct Choices {
    service: Service,
    username: String,
    api_key: String,
    status_name: String,
    name_format: String,
    activity_type: u64,
    share_song: bool,
    share_username: bool,
    hide_with_spotify: bool,
    hide_with_game: bool,
    hide_with_other: bool,
    status_display: u64,
    without_art: String,
    service_logo: bool,
    album_cover: bool,
    application_id: String,
    service_url: String,
    listenbrainz_url: String,
    listenbrainz_site: String,
    cover_art_url: String,
}

#[derive(Default)]
pub struct MusicRichPresence {
    choices: Choices,
    base: Option<Map<String, Value>>,
    track: Option<Track>,
    art: Option<(String, String)>,
    logo: Option<String>,
    logo_since: Option<Timestamp>,
    last_poll: Option<Timestamp>,
    polling_since: Option<Timestamp>,
    cover: Option<String>,
    covers_since: Option<Timestamp>,
    covers_done: bool,
    shown: bool,
    generation: u64,
    effects: Vec<Effect>,
}

fn clipped(text: &str) -> String {
    text.trim().chars().take(MAX_FIELD_CHARS).collect()
}

fn named(object: &Value, key: &str) -> String {
    match object.get(key) {
        Some(Value::String(text)) => text.clone(),
        Some(inner) => inner
            .get("#text")
            .or_else(|| inner.get("name"))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        None => String::new(),
    }
}

fn now_playing(answer: &Value) -> Option<Track> {
    let track = answer
        .get("recenttracks")?
        .get("track")?
        .as_array()?
        .first()?;
    let playing = track
        .get("@attr")
        .and_then(|attributes| attributes.get("nowplaying"))
        .and_then(Value::as_str)
        == Some("true");

    if !playing {
        return None;
    }

    let image = track
        .get("image")
        .and_then(Value::as_array)
        .and_then(|images| images.last())
        .and_then(|image| image.get("#text"))
        .and_then(Value::as_str)
        .filter(|url| url.starts_with("https://") && !url.contains(MISSING_ART))
        .map(str::to_owned);

    Some(Track {
        name: named(track, "name"),
        artist: named(track, "artist"),
        album: named(track, "album"),
        url: named(track, "url"),
        image,
        covers: Vec::new(),
    })
    .filter(|track| !track.name.is_empty())
}

fn is_mbid(candidate: &str) -> bool {
    candidate.len() == MBID_LENGTH
        && candidate
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() || byte == b'-')
}

fn listening_now(answer: &Value, site: &str) -> Option<Track> {
    let listen = answer.get("payload")?.get("listens")?.as_array()?.first()?;

    if listen.get("playing_now").and_then(Value::as_bool) != Some(true) {
        return None;
    }

    let metadata = listen.get("track_metadata")?;
    let info = metadata.get("additional_info").unwrap_or(&Value::Null);
    let field = |object: &Value, key: &str| {
        object
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned()
    };
    let mbid = |key: &str| {
        info.get(key)
            .and_then(Value::as_str)
            .filter(|id| is_mbid(id))
    };

    let covers = [
        ("release", "release_mbid"),
        ("release-group", "release_group_mbid"),
    ]
    .into_iter()
    .filter_map(|(kind, key)| Some(format!("/{kind}/{}", mbid(key)?)))
    .collect();
    let url = mbid("recording_mbid")
        .map(|id| format!("{site}/track/{id}"))
        .unwrap_or_default();
    let image = info
        .get("origin_url")
        .and_then(Value::as_str)
        .and_then(youtube::id_from_page)
        .map(|id| youtube::thumbnail(&id));

    Some(Track {
        name: field(metadata, "track_name"),
        artist: field(metadata, "artist_name"),
        album: field(metadata, "release_name"),
        url,
        image,
        covers,
    })
    .filter(|track| !track.name.is_empty())
}

fn front_cover(answer: &Value) -> Option<String> {
    let images = answer.get("images")?.as_array()?;
    let front = images
        .iter()
        .find(|image| image.get("front").and_then(Value::as_bool) == Some(true))
        .or_else(|| images.first())?;
    let url = front
        .get("thumbnails")
        .and_then(|thumbnails| thumbnails.get("large").or_else(|| thumbnails.get("500")))
        .or_else(|| front.get("image"))
        .and_then(Value::as_str)?;

    let secure = match url.strip_prefix("http://") {
        Some(rest) => format!("https://{rest}"),
        None => url.to_owned(),
    };

    secure.starts_with("https://").then_some(secure)
}

fn uploaded_asset(fetched: &Fetched) -> Option<(String, String)> {
    let answer = fetched.success_json()?;
    let first = answer.as_array()?.first()?;

    Some((
        first.get("url")?.as_str()?.to_owned(),
        format!("mp:{}", first.get("external_asset_path")?.as_str()?),
    ))
}

fn is_spotify(activity: &Value) -> bool {
    let party = activity
        .get("party")
        .and_then(|party| party.get("id"))
        .and_then(Value::as_str)
        .is_some_and(|id| id.starts_with("spotify:"));
    let named = activity.get("type").and_then(Value::as_u64) == Some(LISTENING)
        && activity.get("name").and_then(Value::as_str) == Some("Spotify");

    party || named
}

impl MusicRichPresence {
    fn is_own(&self, activity: &Value) -> bool {
        activity.get("application_id").and_then(Value::as_str)
            == Some(self.choices.application_id.as_str())
    }

    fn activity_name(&self, track: &Track) -> String {
        let name = match self.choices.name_format.as_str() {
            "artist-first" => format!("{} - {}", track.artist, track.name),
            "song-first" => format!("{} - {}", track.name, track.artist),
            "artist" => track.artist.clone(),
            "song" => track.name.clone(),
            "album" => track.album.clone(),
            _ => self.choices.status_name.clone(),
        };

        if name.trim().is_empty() {
            clipped(&track.name)
        } else {
            clipped(&name)
        }
    }

    fn activity(&self) -> Option<Value> {
        let track = self.track.as_ref()?;
        let others = self
            .base
            .as_ref()
            .and_then(|base| base.get("activities"))
            .and_then(Value::as_array)
            .map_or(&[][..], Vec::as_slice);
        let hidden = others.iter().any(|activity| {
            (self.choices.hide_with_spotify && is_spotify(activity))
                || (self.choices.hide_with_other
                    && activity.get("type").and_then(Value::as_u64) != Some(CUSTOM_STATUS))
                || (self.choices.hide_with_game
                    && activity.get("type").and_then(Value::as_u64) == Some(PLAYING))
        });

        if hidden {
            return None;
        }

        let kind = self.choices.activity_type;
        let mut activity = json!({
            "application_id": self.choices.application_id,
            "name": self.activity_name(track),
            "type": kind,
            "details": clipped(&track.name),
            "state": clipped(&track.artist),
        });

        if self.choices.status_display != 0 {
            activity["status_display_type"] = json!(self.choices.status_display);
        }

        let mut assets = Map::new();
        let cover = self
            .art
            .as_ref()
            .filter(|(url, _)| self.image().as_ref() == Some(url))
            .map(|(_, asset)| asset);
        let large = match cover {
            Some(asset) => Some(asset),
            None if self.choices.without_art == WITHOUT_ART_HIDE => return None,
            None if self.choices.without_art == WITHOUT_ART_LOGO => self.logo.as_ref(),
            None => None,
        };

        if let Some(asset) = large {
            assets.insert("large_image".into(), json!(asset));
        }

        if self.choices.service_logo
            && cover.is_some()
            && let Some(logo) = &self.logo
        {
            assets.insert("small_image".into(), json!(logo));
        }

        if !track.album.is_empty() {
            assets.insert("large_text".into(), json!(clipped(&track.album)));
        }

        if !assets.is_empty() {
            activity["assets"] = Value::Object(assets);
        }

        let mut buttons = Vec::new();

        if self.choices.share_song && track.url.starts_with("https://") {
            buttons.push(("View Song", track.url.clone()));
        }

        if self.choices.share_username {
            let user = percent_encode(&self.choices.username);

            buttons.push(match self.choices.service {
                Service::LastFm => (
                    "Last.fm Profile",
                    format!("https://www.last.fm/user/{user}"),
                ),
                Service::ListenBrainz => (
                    "ListenBrainz Profile",
                    format!("{}/user/{user}", self.choices.listenbrainz_site),
                ),
            });
        }

        if !buttons.is_empty() {
            activity["buttons"] = json!(buttons.iter().map(|(label, _)| label).collect::<Vec<_>>());
            activity["metadata"] =
                json!({ "button_urls": buttons.iter().map(|(_, url)| url).collect::<Vec<_>>() });
        }

        Some(activity)
    }

    fn presence(&self) -> Option<Value> {
        let mut presence = self.base.clone()?;

        let mut activities: Vec<Value> = presence
            .get("activities")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();

        activities.extend(self.activity());
        presence.insert("activities".into(), Value::Array(activities));

        Some(Value::Object(presence))
    }

    fn tag(&self, tag: &str) -> String {
        format!("{tag}{GENERATION_MARK}{}", self.generation)
    }

    fn current_tag<'a>(&self, tagged: &'a str) -> Option<&'a str> {
        let (tag, generation) = tagged.rsplit_once(GENERATION_MARK)?;

        (generation.parse() == Ok(self.generation)).then_some(tag)
    }

    fn remember_base(&mut self, presence: &Value) {
        let Some(mut base) = presence.as_object().cloned() else {
            return;
        };

        if let Some(activities) = base.get_mut("activities").and_then(Value::as_array_mut) {
            activities.retain(|activity| !self.is_own(activity));
        }

        self.base = Some(base);
    }

    fn send_presence(&mut self) {
        let showing = self.activity().is_some();

        if !showing && !self.shown {
            return;
        }

        if let Some(presence) = self.presence() {
            self.shown = showing;
            self.effects.push(Effect::Gateway(GatewayCommand {
                op: Opcode::PRESENCE_UPDATE,
                data: presence,
            }));
        }
    }

    fn configured(&self) -> bool {
        let keyed =
            self.choices.service == Service::ListenBrainz || !self.choices.api_key.is_empty();

        keyed && !self.choices.username.is_empty() && !self.choices.application_id.is_empty()
    }

    fn poll(&mut self, now: Timestamp) {
        let due = self
            .last_poll
            .is_none_or(|last| now.unix_millis - last.unix_millis >= POLL_MILLIS);

        let polling = self
            .polling_since
            .is_some_and(|since| background::in_flight(since, now));

        if polling || !due {
            return;
        }

        self.polling_since = Some(now);
        self.last_poll = Some(now);

        let user = percent_encode(&self.choices.username);
        let url = match self.choices.service {
            Service::LastFm => format!(
                "{}?method=user.getrecenttracks&user={user}&api_key={}&limit=1&format=json",
                self.choices.service_url,
                percent_encode(&self.choices.api_key)
            ),
            Service::ListenBrainz => format!(
                "{}/1/user/{user}/playing-now",
                self.choices.listenbrainz_url
            ),
        };

        let fetch = Fetch::web(Method::GET, url).tagged(self.tag(TRACKS_TAG));

        background::queue(&mut self.effects, vec![fetch]);
    }

    fn learn_ready(&mut self, ready: &Value) {
        if self.base.is_some() {
            return;
        }

        let own_session = ready.get("session_id").and_then(Value::as_str);
        let session = ready
            .get("sessions")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .find(|session| session.get("session_id").and_then(Value::as_str) == own_session);

        if let Some(status) = session.and_then(|session| session.get("status")) {
            let activities = session
                .and_then(|session| session.get("activities"))
                .cloned()
                .unwrap_or_else(|| json!([]));

            self.remember_base(&json!({
                "status": status,
                "since": 0,
                "activities": activities,
                "afk": false,
            }));
        }
    }

    fn image(&self) -> Option<String> {
        if !self.choices.album_cover {
            return None;
        }

        self.cover
            .clone()
            .or_else(|| self.track.as_ref()?.image.clone())
    }

    fn look_up_covers(&mut self, now: Timestamp) -> bool {
        let looking = self
            .covers_since
            .is_some_and(|since| background::in_flight(since, now));
        let covers: Vec<Fetch> = self
            .track
            .iter()
            .flat_map(|track| &track.covers)
            .map(|path| {
                Fetch::web(Method::GET, format!("{}{path}", self.choices.cover_art_url))
                    .tagged(self.tag(COVER_TAG))
            })
            .collect();

        if covers.is_empty() || self.covers_done {
            self.covers_done = true;
            return false;
        }

        if !looking {
            self.covers_since = Some(now);
            background::queue(&mut self.effects, covers);
        }

        true
    }

    fn asset_request(&self, image: &str, tag: &str) -> Fetch {
        Fetch::discord(
            Method::POST,
            format!(
                "/applications/{}/external-assets",
                self.choices.application_id
            ),
        )
        .json(json!({ "urls": [image] }))
        .tagged(self.tag(tag))
    }

    fn look_up_logo(&mut self, now: Timestamp) {
        let wanted = self.choices.service_logo || self.choices.without_art == WITHOUT_ART_LOGO;
        let looking = self
            .logo_since
            .is_some_and(|since| background::in_flight(since, now));

        if !wanted || looking || self.logo.is_some() || self.track.is_none() {
            return;
        }

        let url = match self.choices.service {
            Service::LastFm => LAST_FM_LOGO,
            Service::ListenBrainz => LISTENBRAINZ_LOGO,
        };
        let fetch = self.asset_request(url, LOGO_TAG);

        self.logo_since = Some(now);
        background::queue(&mut self.effects, vec![fetch]);
    }

    fn on_tracks(&mut self, fetched: &Fetched, now: Timestamp) {
        self.polling_since = None;

        let Some(answer) = fetched.success_json() else {
            return;
        };

        let track = match self.choices.service {
            Service::LastFm => now_playing(&answer),
            Service::ListenBrainz => listening_now(&answer, &self.choices.listenbrainz_site),
        };

        if track == self.track {
            self.look_up_covers(now);
            self.look_up_logo(now);
            return;
        }

        self.track = track;
        self.cover = None;
        self.covers_since = None;
        self.covers_done = false;
        self.look_up_logo(now);

        if !self.look_up_covers(now) {
            self.show_with_art();
        }
    }

    fn on_covers(&mut self, fetched: &[&Fetched]) {
        let base = &self.choices.cover_art_url;
        let wanted: Vec<String> = self
            .track
            .iter()
            .flat_map(|track| &track.covers)
            .map(|path| format!("{base}{path}"))
            .collect();
        let answered = |url: &String| {
            fetched.iter().find(|item| {
                matches!(&item.fetch.target, FetchTarget::Web { url: asked } if asked == url)
            })
        };

        if self.covers_done || !wanted.iter().any(|url| answered(url).is_some()) {
            return;
        }

        let found = wanted
            .iter()
            .filter_map(answered)
            .find_map(|item| item.success_json().and_then(|answer| front_cover(&answer)));

        self.cover = found;
        self.covers_since = None;
        self.covers_done = true;

        self.show_with_art();
    }

    fn show_with_art(&mut self) {
        let needs_art = self
            .image()
            .filter(|image| self.art.as_ref().is_none_or(|(url, _)| url != image));

        match needs_art {
            Some(image) => {
                let fetch = self.asset_request(&image, ART_TAG);

                background::queue(&mut self.effects, vec![fetch]);
            }

            None => self.send_presence(),
        }
    }

    fn on_logo(&mut self, fetched: &Fetched) {
        self.logo_since = None;

        if let Some((_, asset)) = uploaded_asset(fetched) {
            self.logo = Some(asset);
            self.send_presence();
        }
    }

    fn on_art(&mut self, fetched: &Fetched) {
        let asset = uploaded_asset(fetched);

        if asset.is_some() {
            self.art = asset;
        }

        self.send_presence();
    }
}

impl Plugin for MusicRichPresence {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn configure(&mut self, settings: &PluginSettings) {
        let text = |key| settings.text(key).trim().to_owned();
        let address = |key| settings.address(key);

        self.choices = Choices {
            service: match settings.text("service") {
                LISTENBRAINZ => Service::ListenBrainz,
                _ => Service::LastFm,
            },
            username: text("username"),
            api_key: text("api_key"),
            status_name: text("status_name"),
            name_format: text("name_format"),
            activity_type: ACTIVITY_CODES[settings.choice_index("activity_type")],
            share_song: settings.bool("share_song"),
            share_username: settings.bool("share_username"),
            hide_with_spotify: settings.bool("hide_with_spotify"),
            hide_with_game: settings.bool("hide_with_game"),
            hide_with_other: settings.bool(HIDE_WITH_OTHER),
            status_display: DISPLAY_CODES[settings.choice_index(STATUS_DISPLAY)],
            without_art: settings.text(WITHOUT_ART).to_owned(),
            service_logo: settings.bool(SERVICE_LOGO),
            album_cover: settings.bool(SHOW_ALBUM_COVER),
            application_id: text("application_id"),
            service_url: address("service_url").to_owned(),
            listenbrainz_url: address("listenbrainz_url").trim_end_matches('/').to_owned(),
            listenbrainz_site: address("listenbrainz_site")
                .trim_end_matches('/')
                .to_owned(),
            cover_art_url: address("cover_art_url").trim_end_matches('/').to_owned(),
        };
        self.generation += 1;
        self.track = None;
        self.cover = None;
        self.logo = None;
        self.logo_since = None;
        self.covers_since = None;
        self.covers_done = false;
        self.last_poll = None;
        self.polling_since = None;
    }

    fn take_effects(&mut self) -> Vec<Effect> {
        std::mem::take(&mut self.effects)
    }

    fn wants_dispatch(&self, name: &str) -> bool {
        self.configured() && name == "READY"
    }

    fn on_dispatch(&mut self, _context: HookContext<'_>, event: &mut Dispatch) -> DispatchFlow {
        self.learn_ready(&event.data);

        DispatchFlow::Forward
    }

    fn wants_command(&self, op: Opcode) -> bool {
        self.configured()
            && (op == Opcode::HEARTBEAT || op == Opcode::IDENTIFY || op == Opcode::PRESENCE_UPDATE)
    }

    fn on_command(&mut self, context: HookContext<'_>, command: &mut GatewayCommand) -> SendFlow {
        if command.op == Opcode::HEARTBEAT {
            self.poll(context.now);
            return SendFlow::Forward;
        }

        let presence = if command.op == Opcode::IDENTIFY {
            command.data.get_mut("presence")
        } else {
            Some(&mut command.data)
        };

        if let Some(presence) = presence.filter(|presence| presence.is_object()) {
            self.remember_base(presence);

            if let Some(rebuilt) = self.presence() {
                self.shown = self.activity().is_some();
                *presence = rebuilt;
            }
        }

        SendFlow::Forward
    }

    fn on_background_fetched(
        &mut self,
        context: HookContext<'_>,
        fetched: &[Fetched],
    ) -> Vec<Dispatch> {
        let current: Vec<(&str, &Fetched)> = fetched
            .iter()
            .filter_map(|item| Some((self.current_tag(&item.fetch.tag)?, item)))
            .collect();
        let covers: Vec<&Fetched> = current
            .iter()
            .filter(|(tag, _)| *tag == COVER_TAG)
            .map(|(_, item)| *item)
            .collect();

        for (tag, item) in current {
            match tag {
                TRACKS_TAG => self.on_tracks(item, context.now),
                ART_TAG => self.on_art(item),
                LOGO_TAG => self.on_logo(item),
                _ => {}
            }
        }

        if !covers.is_empty() {
            self.on_covers(&covers);
        }

        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use vibecord_plugin_api::{FetchResponse, Session};

    use super::*;
    use crate::testing::{NOW, configured, context, queued, reconfigure};

    fn plugin() -> MusicRichPresence {
        configured(
            MusicRichPresence::default(),
            json!({ "username": "listener", "api_key": "k3y" }),
        )
    }

    fn command(plugin: &mut MusicRichPresence, op: Opcode, data: Value, now: Timestamp) -> Value {
        let session = Session::default();
        let mut command = GatewayCommand { op, data };
        let mut hook = context(&session);

        hook.now = now;
        plugin.on_command(hook, &mut command);

        command.data
    }

    fn effects(plugin: &mut MusicRichPresence) -> (Vec<Fetch>, Vec<Value>) {
        let queued = queued(plugin);
        let presences = queued.gateway.into_iter().map(|sent| sent.data).collect();

        (queued.fetches, presences)
    }

    fn answered(fetch: &Fetch, body: Value) -> Fetched {
        Fetched {
            fetch: fetch.clone(),
            result: Ok(FetchResponse {
                status: 200,
                content_type: Some("application/json".into()),
                body: body.to_string().into_bytes(),
            }),
        }
    }

    fn background(plugin: &mut MusicRichPresence, fetched: &[Fetched]) {
        let session = Session::default();

        plugin.on_background_fetched(context(&session), fetched);
    }

    fn playing(image: &str) -> Value {
        json!({
            "recenttracks": {
                "track": [{
                    "name": "Song",
                    "artist": { "#text": "Band" },
                    "album": { "#text": "Record" },
                    "url": "https://www.last.fm/music/Band/_/Song",
                    "image": [{ "size": "small", "#text": "https://lastfm.freetls.fastly.net/i/u/34s/x.jpg" }, { "size": "extralarge", "#text": image }],
                    "@attr": { "nowplaying": "true" },
                }],
            },
        })
    }

    fn later(seconds: i64) -> Timestamp {
        Timestamp::from_unix_millis(NOW.unix_millis + seconds * 1000)
    }

    fn showing(overrides: Value, image: &str, base: Value) -> Option<Value> {
        let mut settings = json!({ "username": "listener", "api_key": "k3y" });

        if let (Some(settings), Some(overrides)) = (settings.as_object_mut(), overrides.as_object())
        {
            settings.extend(overrides.clone());
        }

        let mut plugin = configured(MusicRichPresence::default(), settings);

        command(
            &mut plugin,
            Opcode::PRESENCE_UPDATE,
            json!({ "status": "online", "activities": base.clone() }),
            NOW,
        );
        command(&mut plugin, Opcode::HEARTBEAT, json!(1), NOW);

        let (polls, _) = effects(&mut plugin);
        let answer = answered(&polls[0], playing(image));

        background(&mut plugin, &[answer]);

        let (uploads, _) = effects(&mut plugin);
        let answers: Vec<Fetched> = uploads
            .iter()
            .map(|upload| {
                let logo = upload.tag.starts_with(LOGO_TAG);
                let url = if logo { LAST_FM_LOGO } else { image };
                let path = if logo { "logo" } else { "cover" };

                answered(upload, json!([{ "url": url, "external_asset_path": path }]))
            })
            .collect();

        background(&mut plugin, &answers);

        command(
            &mut plugin,
            Opcode::PRESENCE_UPDATE,
            json!({ "status": "online", "activities": base }),
            NOW,
        )["activities"]
            .as_array()
            .and_then(|activities| {
                activities
                    .iter()
                    .find(|activity| activity["name"] == "some music")
            })
            .cloned()
    }

    const COVER: &str = "https://lastfm.example/cover.png";

    #[test]
    fn the_defaults_show_the_cover_and_song_button_only() {
        let activity = showing(json!({}), COVER, json!([])).unwrap();

        assert_eq!(activity["assets"]["large_image"], json!("mp:cover"));
        assert!(activity["assets"].get("small_image").is_none());
        assert!(activity.get("status_display_type").is_none());
        assert_eq!(activity["buttons"], json!(["View Song"]));
    }

    #[test]
    fn the_member_list_field_logo_cover_and_buttons_follow_the_settings() {
        let song = showing(json!({ "status_display": "song" }), COVER, json!([])).unwrap();
        let logo = showing(json!({ "service_logo": true }), COVER, json!([])).unwrap();
        let bare = showing(
            json!({ "show_album_cover": false, "show_buttons": false }),
            COVER,
            json!([]),
        )
        .unwrap();

        assert_eq!(song["status_display_type"], json!(2));
        assert_eq!(logo["assets"]["small_image"], json!("mp:logo"));
        assert!(bare["assets"].get("large_image").is_none());
        assert!(bare.get("buttons").is_none());
    }

    #[test]
    fn a_missing_cover_is_shown_replaced_or_hides_it() {
        let shown = showing(json!({}), "", json!([])).unwrap();
        let logo = showing(json!({ "without_art": "logo" }), "", json!([])).unwrap();
        let hidden = showing(json!({ "without_art": "hide" }), "", json!([]));

        assert!(shown["assets"].get("large_image").is_none());
        assert_eq!(logo["assets"]["large_image"], json!("mp:logo"));
        assert_eq!(hidden, None);
    }

    #[test]
    fn another_activity_hides_it_only_when_asked() {
        let custom = json!([{ "type": 4, "name": "Custom Status" }]);
        let watching = json!([{ "type": 3, "name": "Films" }]);
        let hides = json!({ "hide_with_other_activity": true });
        let kept = showing(json!({}), COVER, watching.clone()).unwrap();

        let alone = showing(hides.clone(), COVER, custom).unwrap();

        assert_eq!(kept["name"], json!("some music"));
        assert_eq!(alone["name"], json!("some music"));
        assert_eq!(showing(hides, COVER, watching), None);
    }

    #[test]
    fn heartbeats_poll_last_fm_at_most_every_thirty_seconds() {
        let mut plugin = plugin();

        assert!(
            !configured(MusicRichPresence::default(), json!({ "username": "x" }))
                .wants_command(Opcode::HEARTBEAT)
        );

        command(&mut plugin, Opcode::HEARTBEAT, json!(1), NOW);

        let (fetches, _) = effects(&mut plugin);

        assert_eq!(
            fetches[0].target,
            FetchTarget::Web {
                url: format!(
                    "{DEFAULT_SERVICE}?method=user.getrecenttracks&user=listener&api_key=k3y&limit=1&format=json"
                )
            }
        );

        background(&mut plugin, &[answered(&fetches[0], json!({}))]);
        command(&mut plugin, Opcode::HEARTBEAT, json!(2), later(10));

        assert!(effects(&mut plugin).0.is_empty());

        command(&mut plugin, Opcode::HEARTBEAT, json!(3), later(41));

        assert_eq!(effects(&mut plugin).0.len(), 1);
    }

    #[test]
    fn a_reply_asked_before_a_settings_change_is_dropped() {
        let mut plugin = plugin();

        command(&mut plugin, Opcode::HEARTBEAT, json!(1), NOW);

        let (stale, _) = effects(&mut plugin);

        reconfigure(
            &mut plugin,
            json!({ "username": "someone-else", "api_key": "k3y" }),
        );
        background(
            &mut plugin,
            &[answered(
                &stale[0],
                playing("https://lastfm.freetls.fastly.net/i/u/300x300/a.jpg"),
            )],
        );

        assert_eq!(effects(&mut plugin), (Vec::new(), Vec::new()));
    }

    #[test]
    fn a_playing_track_becomes_an_activity_with_its_art() {
        let mut plugin = plugin();
        let custom_status = json!({ "type": 4, "name": "Custom Status", "state": "hi" });

        command(
            &mut plugin,
            Opcode::PRESENCE_UPDATE,
            json!({ "status": "dnd", "since": 0, "afk": false, "activities": [custom_status] }),
            NOW,
        );
        command(&mut plugin, Opcode::HEARTBEAT, json!(1), NOW);

        let (fetches, _) = effects(&mut plugin);
        let art = "https://lastfm.freetls.fastly.net/i/u/300x300/cover.jpg";

        background(&mut plugin, &[answered(&fetches[0], playing(art))]);

        let (fetches, presences) = effects(&mut plugin);

        assert!(presences.is_empty());
        assert_eq!(
            fetches[0].target,
            FetchTarget::Discord {
                route: format!("/applications/{DEFAULT_APPLICATION}/external-assets")
            }
        );
        assert_eq!(fetches[0].body, Some(json!({ "urls": [art] })));

        background(
            &mut plugin,
            &[answered(
                &fetches[0],
                json!([{ "url": art, "external_asset_path": "external/abc/cover.jpg" }]),
            )],
        );

        let (_, presences) = effects(&mut plugin);

        assert_eq!(
            presences,
            vec![json!({
                "status": "dnd",
                "since": 0,
                "afk": false,
                "activities": [
                    { "type": 4, "name": "Custom Status", "state": "hi" },
                    {
                        "application_id": DEFAULT_APPLICATION,
                        "name": "some music",
                        "type": 2,
                        "details": "Song",
                        "state": "Band",
                        "assets": { "large_image": "mp:external/abc/cover.jpg", "large_text": "Record" },
                        "buttons": ["View Song"],
                        "metadata": { "button_urls": ["https://www.last.fm/music/Band/_/Song"] },
                    },
                ],
            })]
        );

        let resent = command(
            &mut plugin,
            Opcode::PRESENCE_UPDATE,
            presences[0].clone(),
            NOW,
        );

        assert_eq!(resent, presences[0]);
    }

    #[test]
    fn stopping_clears_the_activity_once_and_spotify_hides_it() {
        let mut plugin = configured(
            MusicRichPresence::default(),
            json!({ "username": "listener", "api_key": "k3y", "share_song": false, "name_format": "artist-first" }),
        );
        let session = Session::default();
        let mut ready = Dispatch::new(
            "READY",
            Some(1),
            json!({ "session_id": "s1", "sessions": [{ "session_id": "s0", "status": "idle" }, { "session_id": "s1", "status": "online", "activities": [] }] }),
        );

        plugin.on_dispatch(context(&session), &mut ready);
        command(&mut plugin, Opcode::HEARTBEAT, json!(1), NOW);

        let (fetches, _) = effects(&mut plugin);

        background(&mut plugin, &[answered(&fetches[0], playing(""))]);

        let (_, shown) = effects(&mut plugin);

        assert_eq!(shown[0]["status"], json!("online"));
        assert_eq!(shown[0]["activities"][0]["name"], json!("Band - Song"));

        command(&mut plugin, Opcode::HEARTBEAT, json!(2), later(31));

        let (fetches, _) = effects(&mut plugin);

        background(
            &mut plugin,
            &[answered(
                &fetches[0],
                json!({ "recenttracks": { "track": [{ "name": "Song" }] } }),
            )],
        );

        let (_, cleared) = effects(&mut plugin);

        assert_eq!(
            cleared,
            vec![json!({ "status": "online", "since": 0, "activities": [], "afk": false })]
        );

        let spotify = json!({ "type": 2, "name": "Spotify", "party": { "id": "spotify:1" } });

        command(
            &mut plugin,
            Opcode::PRESENCE_UPDATE,
            json!({ "status": "online", "activities": [spotify.clone()] }),
            NOW,
        );
        command(&mut plugin, Opcode::HEARTBEAT, json!(3), later(62));

        let (fetches, _) = effects(&mut plugin);

        background(&mut plugin, &[answered(&fetches[0], playing(""))]);

        assert!(effects(&mut plugin).1.is_empty());
    }

    const RELEASE: &str = "11111111-2222-3333-4444-555555555555";
    const GROUP: &str = "66666666-7777-8888-9999-000000000000";
    const RECORDING: &str = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";

    fn listenbrainz() -> MusicRichPresence {
        configured(
            MusicRichPresence::default(),
            json!({ "service": "listenbrainz", "username": "listener", "share_username": true }),
        )
    }

    fn listening(name: &str, info: Value) -> Value {
        json!({
            "payload": {
                "listens": [{
                    "playing_now": true,
                    "track_metadata": {
                        "track_name": name,
                        "artist_name": "Band",
                        "release_name": "Record",
                        "additional_info": info,
                    },
                }],
            },
        })
    }

    fn missing(fetch: &Fetch) -> Fetched {
        Fetched {
            fetch: fetch.clone(),
            result: Ok(FetchResponse {
                status: 404,
                content_type: None,
                body: Vec::new(),
            }),
        }
    }

    #[test]
    fn listenbrainz_needs_no_key_and_finds_covers_by_album_id() {
        let mut plugin = listenbrainz();

        command(
            &mut plugin,
            Opcode::PRESENCE_UPDATE,
            json!({ "status": "online", "since": 0, "afk": false, "activities": [] }),
            NOW,
        );
        command(&mut plugin, Opcode::HEARTBEAT, json!(1), NOW);

        let (polls, _) = effects(&mut plugin);

        assert_eq!(
            polls[0].target,
            FetchTarget::Web {
                url: "https://api.listenbrainz.org/1/user/listener/playing-now".into()
            }
        );

        background(
            &mut plugin,
            &[answered(
                &polls[0],
                listening(
                    "Song",
                    json!({ "release_mbid": RELEASE, "release_group_mbid": GROUP, "recording_mbid": RECORDING }),
                ),
            )],
        );

        let (covers, presences) = effects(&mut plugin);

        assert!(presences.is_empty());
        assert_eq!(
            covers
                .iter()
                .map(|fetch| fetch.target.clone())
                .collect::<Vec<_>>(),
            vec![
                FetchTarget::Web {
                    url: format!("https://coverartarchive.org/release/{RELEASE}")
                },
                FetchTarget::Web {
                    url: format!("https://coverartarchive.org/release-group/{GROUP}")
                },
            ]
        );

        let cover = "http://coverartarchive.org/release/x/1-500.jpg";

        background(
            &mut plugin,
            &[
                missing(&covers[0]),
                answered(
                    &covers[1],
                    json!({ "images": [{ "front": false, "image": "http://other" }, { "front": true, "thumbnails": { "large": cover } }] }),
                ),
            ],
        );

        let (art, _) = effects(&mut plugin);

        assert_eq!(
            art[0].body,
            Some(json!({ "urls": ["https://coverartarchive.org/release/x/1-500.jpg"] }))
        );

        background(
            &mut plugin,
            &[answered(
                &art[0],
                json!([{ "url": "https://coverartarchive.org/release/x/1-500.jpg", "external_asset_path": "external/c" }]),
            )],
        );

        let (_, presences) = effects(&mut plugin);
        let activity = &presences[0]["activities"][0];

        assert_eq!(activity["assets"]["large_image"], json!("mp:external/c"));
        assert_eq!(
            activity["buttons"],
            json!(["View Song", "ListenBrainz Profile"])
        );
        assert_eq!(
            activity["metadata"]["button_urls"],
            json!([
                format!("https://listenbrainz.org/track/{RECORDING}"),
                "https://listenbrainz.org/user/listener",
            ])
        );
    }

    #[test]
    fn listenbrainz_falls_back_to_youtube_art_and_ignores_stale_covers() {
        let mut plugin = listenbrainz();

        command(&mut plugin, Opcode::HEARTBEAT, json!(1), NOW);

        let (polls, _) = effects(&mut plugin);

        background(
            &mut plugin,
            &[answered(
                &polls[0],
                listening("First", json!({ "release_mbid": RELEASE })),
            )],
        );

        let (first_covers, _) = effects(&mut plugin);

        command(&mut plugin, Opcode::HEARTBEAT, json!(2), later(31));

        let (polls, _) = effects(&mut plugin);

        background(
            &mut plugin,
            &[answered(
                &polls[0],
                listening(
                    "Second",
                    json!({ "origin_url": "https://music.youtube.com/watch?v=dQw4w9WgXcQ", "release_mbid": "not-an-id" }),
                ),
            )],
        );

        let (art, _) = effects(&mut plugin);

        assert_eq!(
            art[0].body,
            Some(json!({ "urls": ["https://i.ytimg.com/vi/dQw4w9WgXcQ/maxresdefault.jpg"] }))
        );

        background(
            &mut plugin,
            &[answered(
                &first_covers[0],
                json!({ "images": [{ "front": true, "image": "https://stale" }] }),
            )],
        );

        assert_eq!(effects(&mut plugin), (Vec::new(), Vec::new()));
    }

    #[test]
    fn the_same_song_polled_again_changes_nothing_and_lost_lookups_are_retried() {
        let mut plugin = listenbrainz();
        let song = || listening("Song", json!({ "release_mbid": RELEASE }));

        command(
            &mut plugin,
            Opcode::PRESENCE_UPDATE,
            json!({ "status": "online", "since": 0, "afk": false, "activities": [] }),
            NOW,
        );
        command(&mut plugin, Opcode::HEARTBEAT, json!(1), NOW);

        let (polls, _) = effects(&mut plugin);

        background(&mut plugin, &[answered(&polls[0], song())]);

        let (lost, _) = effects(&mut plugin);

        assert_eq!(lost.len(), 1);

        command(&mut plugin, Opcode::HEARTBEAT, json!(2), later(31));

        let (polls, _) = effects(&mut plugin);

        background(&mut plugin, &[answered(&polls[0], song())]);

        assert_eq!(effects(&mut plugin), (Vec::new(), Vec::new()));

        command(&mut plugin, Opcode::HEARTBEAT, json!(3), later(62));

        let (polls, _) = effects(&mut plugin);
        let session = Session::default();
        let mut hook = context(&session);

        hook.now = later(62);
        plugin.on_background_fetched(hook, &[answered(&polls[0], song())]);

        let (retried, _) = effects(&mut plugin);

        assert_eq!(retried.len(), 1);

        background(
            &mut plugin,
            &[answered(
                &retried[0],
                json!({ "images": [{ "front": true, "image": "https://coverartarchive.org/c.jpg" }] }),
            )],
        );

        let (art, _) = effects(&mut plugin);

        assert_eq!(
            art[0].body,
            Some(json!({ "urls": ["https://coverartarchive.org/c.jpg"] }))
        );

        background(
            &mut plugin,
            &[answered(
                &art[0],
                json!([{ "url": "https://coverartarchive.org/c.jpg", "external_asset_path": "external/c" }]),
            )],
        );

        let (_, shown) = effects(&mut plugin);

        assert_eq!(shown.len(), 1);

        command(&mut plugin, Opcode::HEARTBEAT, json!(4), later(100));

        let (polls, _) = effects(&mut plugin);

        background(&mut plugin, &[answered(&polls[0], song())]);

        assert_eq!(effects(&mut plugin), (Vec::new(), Vec::new()));
    }
}
