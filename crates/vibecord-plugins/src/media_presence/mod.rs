mod audiobookshelf;
mod jellyfin;
mod navidrome;
mod osu;
mod plex;
mod statsfm;

use http::Method;
use serde_json::{Map, Value, json};
use vibecord_plugin_api::{
    Condition, Dispatch, DispatchFlow, Effect, Fetch, Fetched, GatewayCommand, HookContext, Opcode,
    Options, Plugin, PluginMeta, PluginSettings, SendFlow, SettingSpec, TextRule, Timestamp,
    is_loopback_http,
};

use crate::{
    background,
    rich_presence::{
        CUSTOM_STATUS, OwnPresence, POLL_MILLIS, Polls, clipped, external_asset, uploaded_asset,
    },
};

const SERVICE: &str = "service";
const JELLYFIN: &str = "jellyfin";
const PLEX: &str = "plex";
const NAVIDROME: &str = "navidrome";
const AUDIOBOOKSHELF: &str = "audiobookshelf";
const STATSFM: &str = "statsfm";
const OSU: &str = "osu";
const SERVER_URL: &str = "server_url";
const TOSU_URL: &str = "tosu_url";
const TOKEN: &str = "token";
const PASSWORD: &str = "password";
const USERNAME: &str = "username";
const SHOW_MUSIC: &str = "show_music";
const SHOW_VIDEO: &str = "show_video";
const SHOW_AUDIOBOOKS: &str = "show_audiobooks";
const SHOW_COVER: &str = "show_cover";
const HIDE_WITH_OTHER: &str = "hide_with_other_activity";
const APPLICATION_ID: &str = "application_id";
const DEFAULT_TOSU: &str = "http://127.0.0.1:24050";
const NOW_TAG: &str = "now";
const ART_TAG: &str = "art";
const TIMING_TOLERANCE_MILLIS: i64 = 15_000;
const MAX_BACKOFF_DOUBLINGS: u32 = 3;
const FAILURES_BEFORE_CLEARING: u32 = 2;

const SERVICES: Options = &[
    (JELLYFIN, "Jellyfin"),
    (PLEX, "Plex"),
    (NAVIDROME, "Navidrome"),
    (AUDIOBOOKSHELF, "AudioBookShelf"),
    (STATSFM, "stats.fm"),
    (OSU, "osu! (through tosu)"),
];

const ON_A_SERVER: &[Condition] = &[
    Condition::IsNot(SERVICE, STATSFM),
    Condition::IsNot(SERVICE, OSU),
];
const WITH_TOKEN: &[Condition] = &[
    Condition::IsNot(SERVICE, NAVIDROME),
    Condition::IsNot(SERVICE, STATSFM),
    Condition::IsNot(SERVICE, OSU),
];
const WITH_PASSWORD: &[Condition] = &[Condition::Is(SERVICE, NAVIDROME)];
const WITH_USERNAME: &[Condition] = &[
    Condition::IsNot(SERVICE, AUDIOBOOKSHELF),
    Condition::IsNot(SERVICE, OSU),
];
const WITH_MUSIC: &[Condition] = &[
    Condition::IsNot(SERVICE, AUDIOBOOKSHELF),
    Condition::IsNot(SERVICE, OSU),
];
const WITH_VIDEO: &[Condition] = &[
    Condition::IsNot(SERVICE, NAVIDROME),
    Condition::IsNot(SERVICE, AUDIOBOOKSHELF),
    Condition::IsNot(SERVICE, STATSFM),
    Condition::IsNot(SERVICE, OSU),
];
const WITH_AUDIOBOOKS: &[Condition] = &[
    Condition::IsNot(SERVICE, PLEX),
    Condition::IsNot(SERVICE, NAVIDROME),
    Condition::IsNot(SERVICE, STATSFM),
    Condition::IsNot(SERVICE, OSU),
];
const WITH_PUBLIC_ART: &[Condition] = &[
    Condition::IsNot(SERVICE, JELLYFIN),
    Condition::IsNot(SERVICE, PLEX),
    Condition::IsNot(SERVICE, NAVIDROME),
    Condition::IsNot(SERVICE, AUDIOBOOKSHELF),
];
const WITH_TOSU: &[Condition] = &[Condition::Is(SERVICE, OSU)];

static META: PluginMeta = PluginMeta {
    id: "media-rich-presence",
    name: "Media Rich Presence",
    description: "Shows what you play on Jellyfin, Plex, Navidrome, AudioBookShelf, stats.fm or osu! as your activity. About every 30 seconds it asks only the service you pick: your own server at the address you set, api.stats.fm for stats.fm, or tosu on this machine for osu!. Discord is shown the titles, artists, albums and times of what you play, and for stats.fm and osu! the cover's public address; never your server's address, your token or your user name there.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[],
    chat_commands: &[],
    settings: &[
        SettingSpec::choice(SERVICE, "Where your playing is read from.", JELLYFIN, SERVICES),
        SettingSpec::text(
            SERVER_URL,
            "Your server's address: https://, or http:// only on this machine.",
            "",
        )
        .accepting(TextRule::ServerAddress)
        .requires(ON_A_SERVER),
        SettingSpec::text(
            TOKEN,
            "Jellyfin: an API key. Plex: your X-Plex-Token. AudioBookShelf: an API key.",
            "",
        )
        .requires(WITH_TOKEN)
        .secret(),
        SettingSpec::text(PASSWORD, "Your Navidrome password.", "")
            .requires(WITH_PASSWORD)
            .secret(),
        SettingSpec::text(
            USERNAME,
            "Your user name on the server, the only one whose playing is shown (Jellyfin also takes the user id), or your stats.fm user name.",
            "",
        )
        .requires(WITH_USERNAME),
        SettingSpec::text(TOSU_URL, "Where tosu listens.", DEFAULT_TOSU)
            .accepting(TextRule::ServerAddress)
            .requires(WITH_TOSU),
        SettingSpec::bool(SHOW_MUSIC, "Show music.", true).requires(WITH_MUSIC),
        SettingSpec::bool(SHOW_VIDEO, "Show films and episodes.", true).requires(WITH_VIDEO),
        SettingSpec::bool(SHOW_AUDIOBOOKS, "Show audiobooks and podcasts.", true)
            .requires(WITH_AUDIOBOOKS),
        SettingSpec::bool(SHOW_COVER, "Show the cover art.", true).requires(WITH_PUBLIC_ART),
        SettingSpec::bool(
            HIDE_WITH_OTHER,
            "Hide it while any other activity shows (your custom status does not count).",
            false,
        ),
        SettingSpec::text(
            APPLICATION_ID,
            "The Discord application the activity belongs to (empty uses Equicord's for the service).",
            "",
        ),
    ],
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Service {
    #[default]
    Jellyfin,
    Plex,
    Navidrome,
    AudioBookShelf,
    StatsFm,
    Osu,
}

impl Service {
    fn named(name: &str) -> Self {
        match name {
            PLEX => Self::Plex,
            NAVIDROME => Self::Navidrome,
            AUDIOBOOKSHELF => Self::AudioBookShelf,
            STATSFM => Self::StatsFm,
            OSU => Self::Osu,
            _ => Self::Jellyfin,
        }
    }

    fn default_application(self) -> &'static str {
        match self {
            Self::Jellyfin => "1381368130164625469",
            Self::Plex => "1571314810077843628",
            Self::Navidrome => "1470554657506984069",
            Self::AudioBookShelf => "1381423044907503636",
            Self::StatsFm => "1325126169179197500",
            Self::Osu => "367827983903490050",
        }
    }

    fn request(self, account: &Account) -> Option<Fetch> {
        match self {
            Self::Jellyfin => jellyfin::request(account),
            Self::Plex => plex::request(account),
            Self::Navidrome => navidrome::request(account),
            Self::AudioBookShelf => audiobookshelf::request(account),
            Self::StatsFm => statsfm::request(account),
            Self::Osu => osu::request(account),
        }
    }

    fn playing(self, account: &Account, fetched: &Fetched, now: Timestamp) -> Answer {
        if self == Self::StatsFm && statsfm::says_nothing_plays(fetched) {
            return Some(Vec::new());
        }

        let body = fetched.success_json()?;

        match self {
            Self::Jellyfin => jellyfin::playing(account, &body, now),
            Self::Plex => plex::playing(account, &body, now),
            Self::Navidrome => navidrome::playing(account, &body, now),
            Self::AudioBookShelf => audiobookshelf::playing(&body, now),
            Self::StatsFm => statsfm::playing(&body, now),
            Self::Osu => osu::playing(&body, now),
        }
    }
}

#[derive(Default)]
struct Account {
    address: String,
    token: String,
    password: String,
    username: String,
}

impl Account {
    fn fetch(&self, method: Method, path: &str) -> Option<Fetch> {
        let url = format!("{}{path}", self.address);

        if url.starts_with("https://") && self.address.len() > "https://".len() {
            return Some(Fetch::server(method, url));
        }

        is_loopback_http(&url).then(|| Fetch::loopback(method, url))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Music,
    Video,
    Audiobook,
    Game,
}

impl Kind {
    fn activity_type(self) -> u64 {
        match self {
            Self::Game => 0,
            Self::Music | Self::Audiobook => 2,
            Self::Video => 3,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Timing {
    start: i64,
    end: i64,
}

impl Timing {
    fn at(now: Timestamp, position_millis: i64, duration_millis: i64) -> Option<Self> {
        let start = now.unix_millis - position_millis.max(0);

        (duration_millis > 0).then_some(Self {
            start,
            end: start + duration_millis,
        })
    }

    fn near(self, other: Self) -> bool {
        (self.start - other.start).abs() <= TIMING_TOLERANCE_MILLIS
            && (self.end - other.end).abs() <= TIMING_TOLERANCE_MILLIS
    }
}

#[derive(Clone, Debug, PartialEq)]
struct Playing {
    kind: Kind,
    name: String,
    details: String,
    state: String,
    large_text: String,
    image: Option<String>,
    timing: Option<Timing>,
}

impl Playing {
    fn continues(&self, earlier: &Self) -> bool {
        let same_timing = match (self.timing, earlier.timing) {
            (Some(now), Some(before)) => now.near(before),
            (now, before) => now == before,
        };

        same_timing
            && Self {
                timing: None,
                ..self.clone()
            } == Self {
                timing: None,
                ..earlier.clone()
            }
    }
}

type Answer = Option<Vec<Playing>>;

fn text_of(object: &Value, key: &str) -> String {
    object
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

fn number_of(object: &Value, key: &str) -> i64 {
    object
        .get(key)
        .and_then(|number| {
            number
                .as_i64()
                .or_else(|| number.as_f64().map(|float| float as i64))
        })
        .unwrap_or_default()
}

fn episode_number(season: i64, episode: i64) -> String {
    match (season, episode) {
        (0, 0) => String::new(),
        _ => format!("S{season:02}E{episode:02}"),
    }
}

fn joined(parts: &[&str]) -> String {
    parts
        .iter()
        .filter(|part| !part.is_empty())
        .copied()
        .collect::<Vec<_>>()
        .join(" · ")
}

#[derive(Default)]
struct Choices {
    service: Service,
    account: Account,
    show_music: bool,
    show_video: bool,
    show_audiobooks: bool,
    show_cover: bool,
    hide_with_other: bool,
    application_id: String,
}

impl Choices {
    fn shows(&self, kind: Kind) -> bool {
        match kind {
            Kind::Music => self.show_music,
            Kind::Video => self.show_video,
            Kind::Audiobook => self.show_audiobooks,
            Kind::Game => true,
        }
    }
}

struct Art {
    image: String,
    asset: Option<String>,
}

#[derive(Default)]
pub struct MediaRichPresence {
    choices: Choices,
    presence: OwnPresence,
    polls: Polls,
    playing: Option<Playing>,
    art: Option<Art>,
    art_since: Option<Timestamp>,
    failures: u32,
    effects: Vec<Effect>,
}

fn owned_by(activity: &Value, application_id: &str) -> bool {
    activity.get("application_id").and_then(Value::as_str) == Some(application_id)
}

impl MediaRichPresence {
    fn configured(&self) -> bool {
        !self.choices.application_id.is_empty()
            && self
                .choices
                .service
                .request(&self.choices.account)
                .is_some()
    }

    fn activity(&self) -> Option<Value> {
        let playing = self.playing.as_ref()?;
        let hidden = self.choices.hide_with_other
            && self.presence.others().iter().any(|activity| {
                activity.get("type").and_then(Value::as_u64) != Some(CUSTOM_STATUS)
            });

        if hidden {
            return None;
        }

        let mut activity = json!({
            "application_id": self.choices.application_id,
            "name": clipped(&playing.name),
            "type": playing.kind.activity_type(),
        });
        let mut assets = Map::new();

        for (key, text) in [("details", &playing.details), ("state", &playing.state)] {
            if !text.trim().is_empty() {
                activity[key] = json!(clipped(text));
            }
        }

        if let Some(asset) = self
            .art
            .as_ref()
            .filter(|art| playing.image.as_ref() == Some(&art.image))
            .and_then(|art| art.asset.as_ref())
        {
            assets.insert("large_image".into(), json!(asset));
        }

        if !playing.large_text.trim().is_empty() {
            assets.insert("large_text".into(), json!(clipped(&playing.large_text)));
        }

        if !assets.is_empty() {
            activity["assets"] = Value::Object(assets);
        }

        if let Some(timing) = playing.timing {
            activity["timestamps"] = json!({ "start": timing.start, "end": timing.end });
        }

        Some(activity)
    }

    fn send_presence(&mut self) {
        let activity = self.activity();

        self.effects.extend(self.presence.update(activity));
    }

    fn interval(&self) -> i64 {
        POLL_MILLIS << self.failures.min(MAX_BACKOFF_DOUBLINGS)
    }

    fn poll(&mut self, now: Timestamp) {
        if !self.polls.begin(now, self.interval()) {
            return;
        }

        if let Some(fetch) = self.choices.service.request(&self.choices.account) {
            background::queue(
                &mut self.effects,
                vec![fetch.tagged(self.polls.tag(NOW_TAG))],
            );
        }
    }

    fn unshown_image(&self) -> Option<String> {
        let image = self.playing.as_ref()?.image.clone()?;
        let known = self.art.as_ref().is_some_and(|art| art.image == image);

        (!known).then_some(image)
    }

    fn ask_for_art(&mut self, image: &str, now: Timestamp) {
        if self
            .art_since
            .is_some_and(|since| background::in_flight(since, now))
        {
            return;
        }

        let fetch =
            external_asset(&self.choices.application_id, image).tagged(self.polls.tag(ART_TAG));

        self.art_since = Some(now);
        background::queue(&mut self.effects, vec![fetch]);
    }

    fn show(&mut self, changed: bool, now: Timestamp) {
        match self.unshown_image() {
            Some(image) => self.ask_for_art(&image, now),

            None => {
                let stale = self.playing.is_none() && self.presence.is_shown();

                if changed || stale {
                    self.send_presence();
                }
            }
        }
    }

    fn on_playing(&mut self, fetched: &Fetched, now: Timestamp) {
        self.polls.answered();

        let choices = &self.choices;
        let Some(mut found) = choices.service.playing(&choices.account, fetched, now) else {
            self.failures = self.failures.saturating_add(1);

            if self.failures >= FAILURES_BEFORE_CLEARING {
                self.playing = None;
                self.show(false, now);
            }

            return;
        };

        self.failures = 0;
        found.retain(|playing| self.choices.shows(playing.kind) && !playing.name.is_empty());

        let mut current = found.into_iter().next();

        if let Some(playing) = current.as_mut()
            && !self.choices.show_cover
        {
            playing.image = None;
        }

        let changed = match (&current, &self.playing) {
            (Some(current), Some(earlier)) => !current.continues(earlier),
            (current, earlier) => current.is_some() != earlier.is_some(),
        };

        if changed {
            self.playing = current;
        }

        self.show(changed, now);
    }

    fn on_art(&mut self, fetched: &Fetched) {
        self.art_since = None;

        let asked = fetched
            .fetch
            .body
            .as_ref()
            .and_then(|body| body.get("urls")?.get(0)?.as_str())
            .map(str::to_owned);
        let asset = uploaded_asset(fetched).map(|(_, asset)| asset);

        if let Some(image) = asked {
            self.art = Some(Art { image, asset });
        }

        if self.unshown_image().is_none() {
            self.send_presence();
        }
    }
}

impl Plugin for MediaRichPresence {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn configure(&mut self, settings: &PluginSettings) {
        let text = |key| settings.text(key).trim().to_owned();
        let service = Service::named(settings.text(SERVICE));
        let address = match service {
            Service::Osu => settings.address(TOSU_URL),
            _ => settings.address(SERVER_URL),
        };
        let chosen_application = text(APPLICATION_ID);

        self.choices = Choices {
            service,
            account: Account {
                address: address.trim_end_matches('/').to_owned(),
                token: text(TOKEN),
                password: settings.text(PASSWORD).to_owned(),
                username: text(USERNAME),
            },
            show_music: settings.bool(SHOW_MUSIC),
            show_video: settings.bool(SHOW_VIDEO),
            show_audiobooks: settings.bool(SHOW_AUDIOBOOKS),
            show_cover: settings.bool(SHOW_COVER),
            hide_with_other: settings.bool(HIDE_WITH_OTHER),
            application_id: if chosen_application.is_empty() {
                service.default_application().to_owned()
            } else {
                chosen_application
            },
        };
        self.polls.restart();
        self.playing = None;
        self.art = None;
        self.art_since = None;
        self.failures = 0;
    }

    fn take_effects(&mut self) -> Vec<Effect> {
        std::mem::take(&mut self.effects)
    }

    fn wants_dispatch(&self, name: &str) -> bool {
        self.configured() && name == "READY"
    }

    fn on_dispatch(&mut self, _context: HookContext<'_>, event: &mut Dispatch) -> DispatchFlow {
        let application_id = &self.choices.application_id;

        self.presence
            .learn_ready(&event.data, |activity| owned_by(activity, application_id));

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
            let application_id = &self.choices.application_id;

            self.presence
                .remember(presence, |activity| owned_by(activity, application_id));

            let activity = self.activity();

            self.presence.rewrite(presence, activity);
        }

        SendFlow::Forward
    }

    fn on_background_fetched(
        &mut self,
        context: HookContext<'_>,
        fetched: &[Fetched],
    ) -> Vec<Dispatch> {
        for item in fetched {
            match self.polls.current_tag(&item.fetch.tag) {
                Some(NOW_TAG) => self.on_playing(item, context.now),
                Some(ART_TAG) => self.on_art(item),
                _ => {}
            }
        }

        Vec::new()
    }
}

#[cfg(test)]
mod tests;
