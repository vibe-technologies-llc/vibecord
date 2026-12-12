use vibecord_plugin_api::{
    HookContext, Plugin, PluginMeta, PluginSettings, SettingKind, SettingSpec,
};

const SPOTIFY: &str = "spotify";
const STEAM: &str = "steam";
const EPIC: &str = "epic";
const TIDAL: &str = "tidal";
const APPLE_MUSIC: &str = "apple_music";

const SPOTIFY_HOSTS: &[&str] = &["open.spotify.com"];
const SPOTIFY_KINDS: &[&str] = &[
    "track",
    "album",
    "artist",
    "playlist",
    "user",
    "episode",
    "show",
    "prerelease",
];
const STEAM_HOSTS: &[&str] = &[
    "steamcommunity.com",
    "store.steampowered.com",
    "help.steampowered.com",
];
const EPIC_HOSTS: &[&str] = &["store.epicgames.com"];
const TIDAL_HOSTS: &[&str] = &["tidal.com", "listen.tidal.com"];
const TIDAL_KINDS: &[&str] = &["track", "album", "artist", "playlist", "video", "mix"];
const APPLE_MUSIC_HOSTS: &[&str] = &["music.apple.com", "geo.music.apple.com"];
const APPLE_MUSIC_KINDS: &[&str] = &["album", "artist", "playlist", "song", "curator"];

static META: PluginMeta = PluginMeta {
    id: "open-in-app",
    name: "Open In App",
    description: "Opens Spotify, Steam, Epic Games, Tidal and Apple Music links in their own apps instead of the browser. Needs the injection layer, and the app installed with its link scheme registered.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    settings: &[
        SettingSpec {
            key: SPOTIFY,
            description: "Open open.spotify.com links in the Spotify app.",
            kind: SettingKind::Bool { default: true },
        },
        SettingSpec {
            key: STEAM,
            description: "Open Steam store and community links in the Steam client.",
            kind: SettingKind::Bool { default: true },
        },
        SettingSpec {
            key: EPIC,
            description: "Open store.epicgames.com links in the Epic Games Launcher.",
            kind: SettingKind::Bool { default: false },
        },
        SettingSpec {
            key: TIDAL,
            description: "Open tidal.com links in the Tidal app.",
            kind: SettingKind::Bool { default: true },
        },
        SettingSpec {
            key: APPLE_MUSIC,
            description: "Open music.apple.com links in the Apple Music app.",
            kind: SettingKind::Bool { default: false },
        },
    ],
    message_commands: &[],
    chat_commands: &[],
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Services {
    pub spotify: bool,
    pub steam: bool,
    pub epic: bool,
    pub tidal: bool,
    pub apple_music: bool,
}

#[derive(Default)]
pub struct OpenInApp {
    services: Services,
}

struct WebLink<'a> {
    host: &'a str,
    path: &'a str,
}

impl<'a> WebLink<'a> {
    fn parse(url: &'a str) -> Option<Self> {
        let rest = url
            .strip_prefix("https://")
            .or_else(|| url.strip_prefix("http://"))?;
        let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());

        let (host, tail) = rest.split_at(end);
        let path = tail
            .split(['?', '#'])
            .next()
            .unwrap_or_default()
            .trim_start_matches('/');

        (!host.is_empty() && !host.contains(['@', ':'])).then_some(Self { host, path })
    }

    fn is_on(&self, hosts: &[&str]) -> bool {
        hosts
            .iter()
            .any(|host| self.host.eq_ignore_ascii_case(host))
    }

    fn segments(&self) -> impl Iterator<Item = &'a str> {
        self.path.split('/').filter(|segment| !segment.is_empty())
    }
}

fn is_identifier(segment: &str) -> bool {
    !segment.is_empty()
        && segment
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
}

fn kind_and_id<'a>(
    mut segments: impl Iterator<Item = &'a str>,
    kinds: &[&str],
) -> Option<(&'a str, &'a str)> {
    let kind = segments.next()?;
    let id = segments.next()?;

    (kinds.contains(&kind) && is_identifier(id)).then_some((kind, id))
}

fn spotify(link: &WebLink<'_>) -> Option<String> {
    let mut segments = link.segments().peekable();

    segments.next_if(|segment| segment.starts_with("intl-"));

    let (kind, id) = kind_and_id(segments, SPOTIFY_KINDS)?;

    Some(format!("spotify:{kind}:{id}"))
}

fn tidal(link: &WebLink<'_>) -> Option<String> {
    let mut segments = link.segments().peekable();

    segments.next_if_eq(&"browse");

    let (kind, id) = kind_and_id(segments, TIDAL_KINDS)?;

    Some(format!("tidal://{kind}/{id}"))
}

fn apple_music(link: &WebLink<'_>) -> Option<String> {
    let segments: Vec<&str> = link.segments().collect();
    let kind_at = segments
        .iter()
        .position(|segment| APPLE_MUSIC_KINDS.contains(segment))?;

    (kind_at <= 1 && segments.len() > kind_at + 1)
        .then(|| format!("itunes://music.apple.com/{}", segments.join("/")))
}

fn epic(link: &WebLink<'_>) -> Option<String> {
    (!link.path.is_empty()).then(|| format!("com.epicgames.launcher://store/{}", link.path))
}

fn steam(url: &str, link: &WebLink<'_>) -> Option<String> {
    (!link.path.is_empty()).then(|| format!("steam://openurl/{url}"))
}

pub fn app_link(url: &str, services: Services) -> Option<String> {
    let link = WebLink::parse(url)?;

    if services.spotify && link.is_on(SPOTIFY_HOSTS) {
        spotify(&link)
    } else if services.steam && link.is_on(STEAM_HOSTS) {
        steam(url, &link)
    } else if services.epic && link.is_on(EPIC_HOSTS) {
        epic(&link)
    } else if services.tidal && link.is_on(TIDAL_HOSTS) {
        tidal(&link)
    } else if services.apple_music && link.is_on(APPLE_MUSIC_HOSTS) {
        apple_music(&link)
    } else {
        None
    }
}

impl Plugin for OpenInApp {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn configure(&mut self, settings: &PluginSettings) {
        self.services = Services {
            spotify: settings.bool(SPOTIFY),
            steam: settings.bool(STEAM),
            epic: settings.bool(EPIC),
            tidal: settings.bool(TIDAL),
            apple_music: settings.bool(APPLE_MUSIC),
        };
    }

    fn on_open_link(&mut self, _context: HookContext<'_>, link: &mut String) {
        if let Some(app) = app_link(link, self.services) {
            *link = app;
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use vibecord_plugin_api::Session;

    use super::*;
    use crate::testing::{configured, context};

    const ALL: Services = Services {
        spotify: true,
        steam: true,
        epic: true,
        tidal: true,
        apple_music: true,
    };

    fn opened(plugin: &mut OpenInApp, url: &str) -> String {
        let session = Session::default();
        let mut link = url.to_owned();

        plugin.on_open_link(context(&session), &mut link);

        link
    }

    #[test]
    fn spotify_links_become_spotify_uris() {
        let track = app_link(
            "https://open.spotify.com/track/4cOdK2wGLETKBW3PvgPWqT?si=abc123",
            ALL,
        );
        let regional = app_link(
            "https://open.spotify.com/intl-de/album/1ATL5GLyefJaxhQzSPVrLX",
            ALL,
        );
        let home = app_link("https://open.spotify.com/", ALL);
        let unknown = app_link("https://open.spotify.com/genre/pop", ALL);

        assert_eq!(
            track.as_deref(),
            Some("spotify:track:4cOdK2wGLETKBW3PvgPWqT")
        );
        assert_eq!(
            regional.as_deref(),
            Some("spotify:album:1ATL5GLyefJaxhQzSPVrLX")
        );
        assert_eq!(home, None);
        assert_eq!(unknown, None);
    }

    #[test]
    fn steam_links_open_through_the_client() {
        let store = app_link("https://store.steampowered.com/app/620/Portal_2/", ALL);
        let root = app_link("https://store.steampowered.com", ALL);

        assert_eq!(
            store.as_deref(),
            Some("steam://openurl/https://store.steampowered.com/app/620/Portal_2/")
        );
        assert_eq!(root, None);
    }

    #[test]
    fn epic_tidal_and_apple_music_links_have_their_own_schemes() {
        let epic = app_link("https://store.epicgames.com/en-US/p/fortnite", ALL);
        let tidal = app_link("https://tidal.com/browse/track/77646168?u", ALL);
        let listen = app_link("https://listen.tidal.com/album/77646164", ALL);
        let apple = app_link(
            "https://music.apple.com/us/album/the-dark-side-of-the-moon/1065973699?i=1",
            ALL,
        );

        assert_eq!(
            epic.as_deref(),
            Some("com.epicgames.launcher://store/en-US/p/fortnite")
        );
        assert_eq!(tidal.as_deref(), Some("tidal://track/77646168"));
        assert_eq!(listen.as_deref(), Some("tidal://album/77646164"));
        assert_eq!(
            apple.as_deref(),
            Some("itunes://music.apple.com/us/album/the-dark-side-of-the-moon/1065973699")
        );
    }

    #[test]
    fn other_sites_and_lookalike_hosts_stay_web_links() {
        let other = app_link("https://example.com/track/abc", ALL);
        let lookalike = app_link("https://open.spotify.com.example.com/track/abc", ALL);
        let credentials = app_link("https://user@open.spotify.com/track/abc", ALL);
        let plain = app_link("spotify:track:abc", ALL);

        assert_eq!(other, None);
        assert_eq!(lookalike, None);
        assert_eq!(credentials, None);
        assert_eq!(plain, None);
    }

    #[test]
    fn only_the_services_turned_on_are_rewritten() {
        let mut plugin = configured(OpenInApp::default(), json!({ "spotify": false }));

        let spotify = opened(&mut plugin, "https://open.spotify.com/track/abc");
        let steam = opened(&mut plugin, "https://steamcommunity.com/id/someone");
        let epic = opened(&mut plugin, "https://store.epicgames.com/en-US/p/fortnite");

        assert_eq!(spotify, "https://open.spotify.com/track/abc");
        assert_eq!(
            steam,
            "steam://openurl/https://steamcommunity.com/id/someone"
        );
        assert_eq!(epic, "https://store.epicgames.com/en-US/p/fortnite");
    }
}
