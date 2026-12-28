use vibecord_plugin_api::{
    FetchError, FetchResponse, FetchTarget, PluginSettings, Session, SettingsError,
};

use super::*;
use crate::{
    music_rich_presence::MusicRichPresence,
    testing::{NOW, configured, context, queued, reconfigure},
};

const HOME: &str = "https://media.home.example:8920";

fn after(millis: i64) -> Timestamp {
    Timestamp::from_unix_millis(NOW.unix_millis + millis)
}

fn command<P: Plugin>(plugin: &mut P, op: Opcode, data: Value, now: Timestamp) -> Value {
    let session = Session::default();
    let mut command = GatewayCommand { op, data };
    let mut hook = context(&session);

    hook.now = now;
    plugin.on_command(hook, &mut command);

    command.data
}

fn sent<P: Plugin>(plugin: &mut P) -> (Vec<Fetch>, Vec<Value>) {
    let queued = queued(plugin);
    let presences = queued.gateway.into_iter().map(|sent| sent.data).collect();

    (queued.fetches, presences)
}

fn replied(fetch: &Fetch, status: u16, body: Value) -> Fetched {
    Fetched {
        fetch: fetch.clone(),
        result: Ok(FetchResponse {
            status,
            content_type: Some("application/json".into()),
            body: body.to_string().into_bytes(),
        }),
    }
}

fn background<P: Plugin>(plugin: &mut P, fetched: Fetched, now: Timestamp) {
    let session = Session::default();
    let mut hook = context(&session);

    hook.now = now;
    plugin.on_background_fetched(hook, &[fetched]);
}

fn idle(activities: Value) -> Value {
    json!({ "status": "online", "since": 0, "afk": false, "activities": activities })
}

fn plugin(settings: Value) -> MediaRichPresence {
    let mut plugin = configured(MediaRichPresence::default(), settings);

    command(&mut plugin, Opcode::PRESENCE_UPDATE, idle(json!([])), NOW);

    plugin
}

fn polled(plugin: &mut MediaRichPresence, now: Timestamp) -> Fetch {
    command(plugin, Opcode::HEARTBEAT, json!(1), now);

    let (mut fetches, _) = sent(plugin);

    assert_eq!(fetches.len(), 1);

    fetches.remove(0)
}

fn answer(plugin: &mut MediaRichPresence, body: Value, now: Timestamp) -> Vec<Value> {
    let fetch = polled(plugin, now);

    background(plugin, replied(&fetch, 200, body), now);

    sent(plugin).1
}

fn jellyfin() -> Value {
    json!({ "server_url": format!("{HOME}/"), "token": "s3cret", "username": "Me" })
}

fn jellyfin_session(user: &str, paused: bool, item: Value) -> Value {
    json!({
        "UserName": user,
        "UserId": "0123456789abcdef0123456789abcdef",
        "PlayState": { "IsPaused": paused, "PositionTicks": 600_000_000_i64 },
        "NowPlayingItem": item,
    })
}

fn episode() -> Value {
    json!({
        "Name": "Pilot",
        "Type": "Episode",
        "MediaType": "Video",
        "SeriesName": "The Show",
        "ParentIndexNumber": 1,
        "IndexNumber": 2,
        "RunTimeTicks": 18_000_000_000_i64,
        "Path": "/srv/media/The Show/pilot.mkv",
    })
}

fn url_of(fetch: &Fetch) -> &str {
    match &fetch.target {
        FetchTarget::Server { url } | FetchTarget::Loopback { url } | FetchTarget::Web { url } => {
            url
        }

        other => panic!("unexpected target {other:?}"),
    }
}

fn header<'a>(fetch: &'a Fetch, name: &str) -> Option<&'a str> {
    fetch
        .headers
        .iter()
        .find(|(header, _)| header == name)
        .map(|(_, value)| value.as_str())
}

fn assert_private(presences: &[Value]) {
    let text = json!(presences).to_string();

    for secret in ["home.example", "s3cret", "/srv/", "Me\""] {
        assert!(!text.contains(secret), "{secret} in {text}");
    }
}

#[test]
fn jellyfin_episodes_are_watched_with_their_times() {
    let mut plugin = plugin(jellyfin());

    let fetch = polled(&mut plugin, NOW);

    assert_eq!(url_of(&fetch), format!("{HOME}/Sessions"));
    assert!(matches!(fetch.target, FetchTarget::Server { .. }));
    assert_eq!(
        header(&fetch, "Authorization"),
        Some("MediaBrowser Token=\"s3cret\"")
    );

    background(
        &mut plugin,
        replied(
            &fetch,
            200,
            json!([
                jellyfin_session(
                    "Somebody",
                    false,
                    json!({ "Name": "Theirs", "MediaType": "Video" })
                ),
                jellyfin_session("me", false, episode()),
            ]),
        ),
        NOW,
    );

    let (fetches, presences) = sent(&mut plugin);
    let start = NOW.unix_millis - 60_000;

    assert!(fetches.is_empty());
    assert_eq!(
        presences,
        vec![idle(json!([{
            "application_id": "1381368130164625469",
            "name": "The Show",
            "type": 3,
            "details": "The Show",
            "state": "S01E02 · Pilot",
            "timestamps": { "start": start, "end": start + 1_800_000 },
        }]))]
    );

    assert_private(&presences);
}

#[test]
fn pausing_clears_it_once_and_the_same_playback_is_not_resent() {
    let mut plugin = plugin(jellyfin());
    let song = json!({
        "Name": "Song", "Type": "Audio", "MediaType": "Audio",
        "Artists": ["Band"], "Album": "Record",
    });

    let shown = answer(
        &mut plugin,
        json!([jellyfin_session("me", false, song.clone())]),
        NOW,
    );
    let again = answer(
        &mut plugin,
        json!([jellyfin_session("me", false, song.clone())]),
        after(31_000),
    );
    let paused = answer(
        &mut plugin,
        json!([jellyfin_session("me", true, song.clone())]),
        after(62_000),
    );
    let still = answer(
        &mut plugin,
        json!([jellyfin_session("me", true, song)]),
        after(93_000),
    );

    assert_eq!(shown[0]["activities"][0]["type"], json!(2));
    assert_eq!(shown[0]["activities"][0]["name"], json!("Jellyfin"));
    assert_eq!(
        shown[0]["activities"][0]["assets"]["large_text"],
        json!("Record")
    );
    assert!(again.is_empty());
    assert_eq!(paused, vec![idle(json!([]))]);
    assert!(still.is_empty());
}

#[test]
fn kind_switches_and_other_activities_hide_it() {
    let mut no_video = plugin(json!({
        "server_url": HOME, "token": "s3cret", "username": "me", "show_video": false,
    }));
    let body = json!([jellyfin_session("me", false, episode())]);

    assert!(answer(&mut no_video, body.clone(), NOW).is_empty());

    let mut shy = configured(
        MediaRichPresence::default(),
        json!({ "server_url": HOME, "token": "s3cret", "username": "me", "hide_with_other_activity": true }),
    );

    command(
        &mut shy,
        Opcode::PRESENCE_UPDATE,
        idle(json!([{ "type": 0, "name": "A game" }])),
        NOW,
    );

    assert!(answer(&mut shy, body, NOW).is_empty());
}

#[test]
fn plex_shows_only_the_named_users_playing_session() {
    let mut plugin = plugin(json!({
        "service": "plex", "server_url": "https://home.example:32400", "token": "s3cret", "username": "Me",
    }));

    let fetch = polled(&mut plugin, NOW);

    assert_eq!(url_of(&fetch), "https://home.example:32400/status/sessions");
    assert_eq!(header(&fetch, "X-Plex-Token"), Some("s3cret"));
    assert_eq!(header(&fetch, "Accept"), Some("application/json"));

    let session = |user: &str, state: &str, title: &str| {
        json!({
            "type": "track", "title": title, "grandparentTitle": "Band", "parentTitle": "Record",
            "duration": 200_000, "viewOffset": 50_000, "thumb": "/library/metadata/1/thumb/2",
            "User": { "title": user }, "Player": { "state": state },
        })
    };

    background(
        &mut plugin,
        replied(
            &fetch,
            200,
            json!({ "MediaContainer": { "Metadata": [
                session("other", "playing", "Theirs"),
                session("me", "paused", "Paused"),
                session("me", "playing", "Song"),
            ] } }),
        ),
        NOW,
    );

    let (fetches, presences) = sent(&mut plugin);
    let activity = &presences[0]["activities"][0];

    assert!(fetches.is_empty());
    assert_eq!(activity["name"], json!("Plex"));
    assert_eq!(activity["type"], json!(2));
    assert_eq!(activity["details"], json!("Song"));
    assert_eq!(activity["state"], json!("Band"));
    assert!(activity["assets"].get("large_image").is_none());

    assert_private(&presences);
}

#[test]
fn navidrome_authenticates_in_the_body_and_skips_paused_entries() {
    let mut plugin = plugin(json!({
        "service": "navidrome", "server_url": "http://localhost:4533", "password": "s3cret", "username": "Me",
    }));

    let fetch = polled(&mut plugin, NOW);
    let form = String::from_utf8(fetch.raw.as_ref().unwrap().data.clone()).unwrap();

    assert_eq!(url_of(&fetch), "http://localhost:4533/rest/getNowPlaying");
    assert!(matches!(fetch.target, FetchTarget::Loopback { .. }));
    assert!(form.starts_with("u=Me&t="));
    assert!(form.ends_with("&v=1.16.1&c=vibecord&f=json"));
    assert!(!form.contains("s3cret"));

    let entry = |user: &str, state: &str| json!({ "username": user, "state": state, "title": "Song", "artist": "Band", "album": "Record", "duration": 180, "positionMs": 30_000 });
    let response = |entries: Value| json!({ "subsonic-response": { "status": "ok", "nowPlaying": { "entry": entries } } });

    background(
        &mut plugin,
        replied(
            &fetch,
            200,
            response(json!([entry("you", "playing"), entry("me", "playing")])),
        ),
        NOW,
    );

    let (_, shown) = sent(&mut plugin);
    let paused = answer(
        &mut plugin,
        response(json!([entry("me", "paused")])),
        after(31_000),
    );
    let activity = &shown[0]["activities"][0];

    assert_eq!(activity["name"], json!("Navidrome"));
    assert_eq!(activity["application_id"], json!("1470554657506984069"));
    assert_eq!(
        activity["timestamps"],
        json!({ "start": NOW.unix_millis - 30_000, "end": NOW.unix_millis + 150_000 })
    );
    assert_eq!(paused, vec![idle(json!([]))]);

    assert_private(&shown);
}

#[test]
fn audiobookshelf_shows_a_session_only_while_it_is_being_synced() {
    let mut plugin = plugin(json!({
        "service": "audiobookshelf", "server_url": HOME, "token": "s3cret",
    }));

    let fetch = polled(&mut plugin, NOW);

    assert_eq!(
        url_of(&fetch),
        format!("{HOME}/api/me/listening-sessions?itemsPerPage=1")
    );
    assert_eq!(header(&fetch, "Authorization"), Some("Bearer s3cret"));

    let sessions = |updated: i64| {
        json!({ "sessions": [{
            "updatedAt": updated, "currentTime": 100.5, "duration": 3600,
            "displayTitle": "Book", "displayAuthor": "Writer",
            "mediaMetadata": { "series": [{ "name": "Saga" }] },
            "coverPath": "/srv/books/cover.jpg", "libraryItemId": "abc",
        }] })
    };
    let updated = NOW.unix_millis - 5_000;

    background(&mut plugin, replied(&fetch, 200, sessions(updated)), NOW);

    let (_, shown) = sent(&mut plugin);
    let stale = answer(&mut plugin, sessions(updated), after(61_000));
    let activity = &shown[0]["activities"][0];

    assert_eq!(activity["type"], json!(2));
    assert_eq!(activity["details"], json!("Book"));
    assert_eq!(activity["state"], json!("Saga · Writer"));
    assert_eq!(activity["timestamps"]["start"], json!(updated - 100_500));
    assert_eq!(stale, vec![idle(json!([]))]);

    assert_private(&shown);
}

fn statsfm_track(image: &str) -> Value {
    json!({ "item": {
        "isPlaying": true, "progressMs": 1_000,
        "track": {
            "name": "Song", "durationMs": 200_000,
            "artists": [{ "name": "Band" }, { "name": "Guest" }],
            "albums": [{ "name": "Record", "image": image }],
        },
    } })
}

#[test]
fn statsfm_uploads_the_public_cover_first() {
    let mut plugin = plugin(json!({ "service": "statsfm", "username": "a b" }));

    let fetch = polled(&mut plugin, NOW);
    let cover = "https://i.scdn.co/image/abc";

    assert_eq!(
        url_of(&fetch),
        "https://api.stats.fm/api/v1/users/a%20b/streams/current"
    );

    background(&mut plugin, replied(&fetch, 200, statsfm_track(cover)), NOW);

    let (uploads, early) = sent(&mut plugin);

    assert!(early.is_empty());
    assert_eq!(uploads[0].body, Some(json!({ "urls": [cover] })));

    background(
        &mut plugin,
        replied(
            &uploads[0],
            200,
            json!([{ "url": cover, "external_asset_path": "external/c" }]),
        ),
        NOW,
    );

    let (_, shown) = sent(&mut plugin);
    let activity = &shown[0]["activities"][0];
    let nothing = {
        let fetch = polled(&mut plugin, after(31_000));

        background(&mut plugin, replied(&fetch, 404, json!({})), after(31_000));

        sent(&mut plugin).1
    };

    assert_eq!(activity["state"], json!("Band, Guest"));
    assert_eq!(activity["assets"]["large_image"], json!("mp:external/c"));
    assert_eq!(nothing, vec![idle(json!([]))]);
}

#[test]
fn a_refused_cover_upload_still_shows_the_activity_and_private_links_are_not_sent() {
    let mut refused = plugin(json!({ "service": "statsfm", "username": "me" }));

    let fetch = polled(&mut refused, NOW);

    background(
        &mut refused,
        replied(&fetch, 200, statsfm_track("https://i.scdn.co/image/abc")),
        NOW,
    );

    let (uploads, _) = sent(&mut refused);

    background(&mut refused, replied(&uploads[0], 400, json!({})), NOW);

    let (_, shown) = sent(&mut refused);
    let mut signed = plugin(json!({ "service": "statsfm", "username": "me" }));

    let direct = answer(
        &mut signed,
        statsfm_track("https://cdn.example/a.jpg?token=x"),
        NOW,
    );

    assert!(
        shown[0]["activities"][0]["assets"]
            .get("large_image")
            .is_none()
    );
    assert_eq!(direct.len(), 1);
}

fn osu_state(state: i64, player: &str, paused: bool) -> Value {
    json!({
        "state": { "number": state },
        "game": { "paused": paused },
        "profile": { "name": "Me", "banchoStatus": { "number": 0 } },
        "play": { "playerName": player, "mods": { "name": "DT", "rate": 1.5 } },
        "beatmap": {
            "artist": "Band", "title": "Song", "version": "Insane", "mapper": "Mapper", "set": 41,
            "time": { "live": 30_000, "lastObject": 150_000 },
            "stats": { "stars": { "total": 5.4321 } },
        },
        "folders": { "songs": "/srv/osu/Songs" },
    })
}

#[test]
fn osu_shows_your_own_unpaused_play_as_playing() {
    let mut plugin = plugin(json!({ "service": "osu" }));

    let fetch = polled(&mut plugin, NOW);

    assert_eq!(url_of(&fetch), "http://127.0.0.1:24050/json/v2");

    background(
        &mut plugin,
        replied(&fetch, 200, osu_state(2, "Me", false)),
        NOW,
    );

    let (uploads, _) = sent(&mut plugin);
    let cover = "https://assets.ppy.sh/beatmaps/41/covers/list@2x.jpg";

    assert_eq!(uploads[0].body, Some(json!({ "urls": [cover] })));

    background(
        &mut plugin,
        replied(
            &uploads[0],
            200,
            json!([{ "url": cover, "external_asset_path": "external/o" }]),
        ),
        NOW,
    );

    let (_, shown) = sent(&mut plugin);
    let activity = &shown[0]["activities"][0];
    let start = NOW.unix_millis - 20_000;

    assert_eq!(activity["name"], json!("osu!"));
    assert_eq!(activity["type"], json!(0));
    assert_eq!(activity["details"], json!("Band · Song"));
    assert_eq!(activity["state"], json!("[Insane] · +DT · 5.43★"));
    assert_eq!(
        activity["timestamps"],
        json!({ "start": start, "end": start + 100_000 })
    );

    assert_private(&shown);

    for (index, body) in [
        osu_state(2, "Me", true),
        osu_state(2, "Somebody", false),
        osu_state(5, "Me", false),
    ]
    .into_iter()
    .enumerate()
    {
        let presences = answer(&mut plugin, body, after(31_000 * (index as i64 + 1)));

        assert_eq!(presences.len(), usize::from(index == 0));
    }
}

#[test]
fn failures_back_off_and_clear_after_the_second() {
    let mut plugin = plugin(jellyfin());

    answer(
        &mut plugin,
        json!([jellyfin_session("me", false, episode())]),
        NOW,
    );

    let first = polled(&mut plugin, after(31_000));

    background(
        &mut plugin,
        Fetched {
            fetch: first,
            result: Err(FetchError::NoDiscordSession),
        },
        after(31_000),
    );

    assert!(sent(&mut plugin).1.is_empty());

    command(&mut plugin, Opcode::HEARTBEAT, json!(1), after(62_000));

    assert!(sent(&mut plugin).0.is_empty());

    let second = polled(&mut plugin, after(91_000));

    background(&mut plugin, replied(&second, 401, json!({})), after(91_000));

    assert_eq!(sent(&mut plugin).1, vec![idle(json!([]))]);

    command(&mut plugin, Opcode::HEARTBEAT, json!(1), after(200_000));

    assert!(sent(&mut plugin).0.is_empty());

    polled(&mut plugin, after(211_000));
}

#[test]
fn unexpected_answers_are_ignored() {
    for service in [
        "jellyfin",
        "plex",
        "navidrome",
        "audiobookshelf",
        "statsfm",
        "osu",
    ] {
        let mut plugin = plugin(json!({
            "service": service, "server_url": HOME, "token": "t", "password": "p", "username": "me",
        }));

        for (index, body) in [
            json!(null),
            json!("x"),
            json!({ "item": 3 }),
            json!([1, {}]),
        ]
        .into_iter()
        .enumerate()
        {
            let presences = answer(&mut plugin, body, after(300_000 * index as i64));

            assert!(presences.is_empty(), "{service}");
        }
    }
}

#[test]
fn it_is_inert_until_configured_and_never_sends_a_token_in_clear() {
    let inert = [
        json!({}),
        json!({ "server_url": HOME, "username": "me" }),
        json!({ "service": "navidrome", "server_url": HOME, "username": "me" }),
        json!({ "service": "statsfm" }),
    ];

    for settings in inert {
        let plugin = configured(MediaRichPresence::default(), settings.clone());

        assert!(!plugin.wants_command(Opcode::HEARTBEAT), "{settings}");
        assert!(!plugin.wants_dispatch("READY"), "{settings}");
    }

    for refused in [
        "http://192.168.1.5:8096",
        "ftp://home.example",
        "home.example",
    ] {
        let raw = json!({ "server_url": refused });
        let outcome = PluginSettings::resolve(META.settings, raw.as_object().unwrap());

        assert!(
            matches!(outcome, Err(SettingsError::Rejected { .. })),
            "{refused}"
        );
    }

    let message = PluginSettings::resolve(
        META.settings,
        json!({ "server_url": "http://nas/" }).as_object().unwrap(),
    )
    .unwrap_err()
    .to_string();

    assert!(message.contains("unencrypted"), "{message}");
}

#[test]
fn an_answer_to_earlier_settings_is_dropped() {
    let mut plugin = plugin(jellyfin());

    let fetch = polled(&mut plugin, NOW);

    reconfigure(&mut plugin, jellyfin());
    background(
        &mut plugin,
        replied(
            &fetch,
            200,
            json!([jellyfin_session("me", false, episode())]),
        ),
        NOW,
    );

    assert_eq!(sent(&mut plugin), (Vec::new(), Vec::new()));
}

fn through(media: &mut MediaRichPresence, music: &mut MusicRichPresence, presence: Value) -> Value {
    let presence = command(music, Opcode::PRESENCE_UPDATE, presence, NOW);

    command(media, Opcode::PRESENCE_UPDATE, presence, NOW)
}

#[test]
fn it_composes_with_music_rich_presence() {
    let mut media = plugin(jellyfin());
    let mut music = configured(
        MusicRichPresence::default(),
        json!({ "service": "listenbrainz", "username": "me" }),
    );
    let custom = json!({ "type": 4, "name": "Custom Status" });
    let names = |presence: &Value| {
        let mut names: Vec<String> = presence["activities"]
            .as_array()
            .unwrap()
            .iter()
            .map(|activity| activity["name"].as_str().unwrap().to_owned())
            .collect();

        names.sort();
        names
    };

    through(&mut media, &mut music, idle(json!([custom])));

    command(&mut music, Opcode::HEARTBEAT, json!(1), NOW);

    let (polls, _) = sent(&mut music);

    background(
        &mut music,
        replied(
            &polls[0],
            200,
            json!({ "payload": { "listens": [{ "playing_now": true, "track_metadata": { "track_name": "Scrobble", "artist_name": "Band" } }] } }),
        ),
        NOW,
    );

    let (_, from_music) = sent(&mut music);
    let first = through(&mut media, &mut music, from_music[0].clone());
    let from_media = answer(
        &mut media,
        json!([jellyfin_session("me", false, episode())]),
        NOW,
    );
    let both = through(&mut media, &mut music, from_media[0].clone());
    let client = through(&mut media, &mut music, idle(json!([custom])));

    assert_eq!(names(&first), ["Custom Status", "some music"]);
    assert_eq!(names(&both), ["Custom Status", "The Show", "some music"]);
    assert_eq!(names(&client), ["Custom Status", "The Show", "some music"]);
}
