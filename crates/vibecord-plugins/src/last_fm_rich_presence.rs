use http::Method;
use serde_json::{Map, Value, json};
use vibecord_plugin_api::{
    Dispatch, DispatchFlow, Effect, Fetch, Fetched, GatewayCommand, HookContext, Opcode, Plugin,
    PluginMeta, PluginSettings, SendFlow, SettingKind, SettingSpec, Timestamp,
};

use crate::{background, encoding::percent_encode};

const DEFAULT_SERVICE: &str = "https://ws.audioscrobbler.com/2.0/";
const DEFAULT_APPLICATION: &str = "1108588077900898414";
const TRACKS_TAG: &str = "tracks";
const ART_TAG: &str = "art";
const POLL_MILLIS: i64 = 30_000;
const MAX_FIELD_CHARS: usize = 128;
const MISSING_ART: &str = "2a96cbd8b46e442fc41c2b86b821562f";
const LISTENING: u64 = 2;
const PLAYING: u64 = 0;
const NAME_FORMATS: &[&str] = &[
    "status-name",
    "artist-first",
    "song-first",
    "artist",
    "song",
    "album",
];

static META: PluginMeta = PluginMeta {
    id: "last-fm-rich-presence",
    name: "Last.fm Rich Presence",
    description: "Shows what you scrobble to Last.fm as your activity. Needs your Last.fm user name and an API key of your own (last.fm/api/account/create); your user name and key are sent to Last.fm (ws.audioscrobbler.com) about every 30 seconds.",
    authors: &["vibecord"],
    enabled_by_default: false,
    message_commands: &[],
    chat_commands: &[],
    settings: &[
        SettingSpec {
            key: "username",
            description: "Your Last.fm user name.",
            kind: SettingKind::Text { default: "" },
        },
        SettingSpec {
            key: "api_key",
            description: "Your Last.fm API key.",
            kind: SettingKind::Text { default: "" },
        },
        SettingSpec {
            key: "status_name",
            description: "The activity's name when the name format is status-name.",
            kind: SettingKind::Text {
                default: "some music",
            },
        },
        SettingSpec {
            key: "name_format",
            description: "What the activity is called.",
            kind: SettingKind::Choice {
                default: "status-name",
                options: NAME_FORMATS,
            },
        },
        SettingSpec {
            key: "listening",
            description: "Show it as Listening to instead of Playing.",
            kind: SettingKind::Bool { default: true },
        },
        SettingSpec {
            key: "share_song",
            description: "Add a button to the song's Last.fm page.",
            kind: SettingKind::Bool { default: true },
        },
        SettingSpec {
            key: "share_username",
            description: "Add a button to your Last.fm profile.",
            kind: SettingKind::Bool { default: false },
        },
        SettingSpec {
            key: "hide_with_spotify",
            description: "Hide it while Spotify shows as your activity.",
            kind: SettingKind::Bool { default: true },
        },
        SettingSpec {
            key: "hide_with_game",
            description: "Hide it while you play a game.",
            kind: SettingKind::Bool { default: false },
        },
        SettingSpec {
            key: "application_id",
            description: "The Discord application the activity belongs to (Vencord's Last.fm application by default).",
            kind: SettingKind::Text {
                default: DEFAULT_APPLICATION,
            },
        },
        SettingSpec {
            key: "service_url",
            description: "Last.fm's API.",
            kind: SettingKind::Text {
                default: DEFAULT_SERVICE,
            },
        },
    ],
};

#[derive(Clone, Debug, PartialEq)]
struct Track {
    name: String,
    artist: String,
    album: String,
    url: String,
    image: Option<String>,
}

#[derive(Default)]
struct Choices {
    username: String,
    api_key: String,
    status_name: String,
    name_format: String,
    listening: bool,
    share_song: bool,
    share_username: bool,
    hide_with_spotify: bool,
    hide_with_game: bool,
    application_id: String,
    service_url: String,
}

#[derive(Default)]
pub struct LastFmRichPresence {
    choices: Choices,
    base: Option<Map<String, Value>>,
    track: Option<Track>,
    art: Option<(String, String)>,
    last_poll: Option<Timestamp>,
    polling_since: Option<Timestamp>,
    shown: bool,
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
    })
    .filter(|track| !track.name.is_empty())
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

impl LastFmRichPresence {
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
                || (self.choices.hide_with_game
                    && activity.get("type").and_then(Value::as_u64) == Some(PLAYING))
        });

        if hidden {
            return None;
        }

        let kind = if self.choices.listening {
            LISTENING
        } else {
            PLAYING
        };
        let mut activity = json!({
            "application_id": self.choices.application_id,
            "name": self.activity_name(track),
            "type": kind,
            "details": clipped(&track.name),
            "state": clipped(&track.artist),
        });

        let mut assets = Map::new();

        if let Some((url, asset)) = &self.art
            && track.image.as_ref() == Some(url)
        {
            assets.insert("large_image".into(), json!(asset));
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
            buttons.push((
                "Last.fm Profile",
                format!(
                    "https://www.last.fm/user/{}",
                    percent_encode(&self.choices.username)
                ),
            ));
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
        !self.choices.username.is_empty()
            && !self.choices.api_key.is_empty()
            && !self.choices.application_id.is_empty()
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

        let url = format!(
            "{}?method=user.getrecenttracks&user={}&api_key={}&limit=1&format=json",
            self.choices.service_url,
            percent_encode(&self.choices.username),
            percent_encode(&self.choices.api_key)
        );

        background::queue(
            &mut self.effects,
            vec![Fetch::web(Method::GET, url).tagged(TRACKS_TAG)],
        );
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

    fn on_tracks(&mut self, fetched: &Fetched) {
        self.polling_since = None;

        let Some(answer) = fetched
            .response()
            .filter(|response| response.is_success())
            .and_then(|response| response.json())
        else {
            return;
        };

        let track = now_playing(&answer);

        if track == self.track {
            return;
        }

        self.track = track;

        let needs_art = self
            .track
            .as_ref()
            .and_then(|track| track.image.clone())
            .filter(|image| self.art.as_ref().is_none_or(|(url, _)| url != image));

        match needs_art {
            Some(image) => background::queue(
                &mut self.effects,
                vec![
                    Fetch::discord(
                        Method::POST,
                        format!(
                            "/applications/{}/external-assets",
                            self.choices.application_id
                        ),
                    )
                    .json(json!({ "urls": [image] }))
                    .tagged(ART_TAG),
                ],
            ),
            None => self.send_presence(),
        }
    }

    fn on_art(&mut self, fetched: &Fetched) {
        let asset = fetched
            .response()
            .filter(|response| response.is_success())
            .and_then(|response| response.json())
            .and_then(|answer| {
                let first = answer.as_array()?.first()?.clone();

                Some((
                    first.get("url")?.as_str()?.to_owned(),
                    format!("mp:{}", first.get("external_asset_path")?.as_str()?),
                ))
            });

        if asset.is_some() {
            self.art = asset;
        }

        self.send_presence();
    }
}

impl Plugin for LastFmRichPresence {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn configure(&mut self, settings: &PluginSettings) {
        let text = |key| settings.text(key).trim().to_owned();

        self.choices = Choices {
            username: text("username"),
            api_key: text("api_key"),
            status_name: text("status_name"),
            name_format: text("name_format"),
            listening: settings.bool("listening"),
            share_song: settings.bool("share_song"),
            share_username: settings.bool("share_username"),
            hide_with_spotify: settings.bool("hide_with_spotify"),
            hide_with_game: settings.bool("hide_with_game"),
            application_id: text("application_id"),
            service_url: text("service_url"),
        };
        self.track = None;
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
        _context: HookContext<'_>,
        fetched: &[Fetched],
    ) -> Vec<Dispatch> {
        for item in fetched {
            match item.fetch.tag.as_str() {
                TRACKS_TAG => self.on_tracks(item),
                ART_TAG => self.on_art(item),
                _ => {}
            }
        }

        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use vibecord_plugin_api::{FetchResponse, FetchTarget, Session};

    use super::*;
    use crate::testing::{NOW, configured, context};

    fn plugin() -> LastFmRichPresence {
        configured(
            LastFmRichPresence::default(),
            json!({ "username": "listener", "api_key": "k3y" }),
        )
    }

    fn command(plugin: &mut LastFmRichPresence, op: Opcode, data: Value, now: Timestamp) -> Value {
        let session = Session::default();
        let mut command = GatewayCommand { op, data };
        let mut hook = context(&session);

        hook.now = now;
        plugin.on_command(hook, &mut command);

        command.data
    }

    fn effects(plugin: &mut LastFmRichPresence) -> (Vec<Fetch>, Vec<Value>) {
        let mut fetches = Vec::new();
        let mut presences = Vec::new();

        for effect in plugin.take_effects() {
            match effect {
                Effect::Fetch(more) => fetches.extend(more),
                Effect::Gateway(command) => presences.push(command.data),
                Effect::Notify(_) | Effect::Save(_) => {}
            }
        }

        (fetches, presences)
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

    fn background(plugin: &mut LastFmRichPresence, fetched: &[Fetched]) {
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

    #[test]
    fn heartbeats_poll_last_fm_at_most_every_thirty_seconds() {
        let mut plugin = plugin();

        assert!(
            !configured(LastFmRichPresence::default(), json!({ "username": "x" }))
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
            LastFmRichPresence::default(),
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
}
