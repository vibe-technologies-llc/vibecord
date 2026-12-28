use http::Method;
use serde_json::Value;
use vibecord_plugin_api::{Fetch, Timestamp};

use super::{Account, Answer, Kind, Playing, Timing, joined, number_of, text_of};

const NAME: &str = "osu!";
const STATE_PLAY: i64 = 2;
const BANCHO_PLAYING: i64 = 2;

pub(super) fn request(account: &Account) -> Option<Fetch> {
    account.fetch(Method::GET, "/json/v2")
}

fn is_own_play(body: &Value) -> bool {
    let playing_online = body
        .pointer("/profile/banchoStatus/number")
        .and_then(Value::as_i64)
        == Some(BANCHO_PLAYING);
    let player = body.pointer("/play/playerName").and_then(Value::as_str);
    let own = body.pointer("/profile/name").and_then(Value::as_str);

    playing_online || player.is_some_and(|player| !player.is_empty() && own == Some(player))
}

fn map_playing(body: &Value, now: Timestamp) -> Option<Playing> {
    let in_play = body.pointer("/state/number").and_then(Value::as_i64) == Some(STATE_PLAY);
    let paused = body.pointer("/game/paused").and_then(Value::as_bool) == Some(true);

    if !in_play || paused || !is_own_play(body) {
        return None;
    }

    let map = body.get("beatmap")?;
    let time = map.get("time")?;
    let artist = text_of(map, "artist");
    let title = text_of(map, "title");
    let version = text_of(map, "version");
    let mods = body
        .pointer("/play/mods/name")
        .and_then(Value::as_str)
        .filter(|mods| !mods.is_empty())
        .map(|mods| format!("+{mods}"))
        .unwrap_or_default();
    let stars = map
        .pointer("/stats/stars/total")
        .and_then(Value::as_f64)
        .filter(|stars| *stars > 0.0)
        .map(|stars| format!("{stars:.2}★"))
        .unwrap_or_default();
    let rate = body
        .pointer("/play/mods/rate")
        .and_then(Value::as_f64)
        .filter(|rate| *rate > 0.0)
        .unwrap_or(1.0);
    let at_rate = |millis: i64| (millis as f64 / rate) as i64;
    let set = number_of(map, "set");
    let difficulty = if version.is_empty() {
        String::new()
    } else {
        format!("[{version}]")
    };

    Some(Playing {
        kind: Kind::Game,
        name: NAME.to_owned(),
        details: joined(&[&artist, &title]),
        state: joined(&[&difficulty, &mods, &stars]),
        large_text: text_of(map, "mapper"),
        image: (set > 0)
            .then(|| format!("https://assets.ppy.sh/beatmaps/{set}/covers/list@2x.jpg")),
        timing: Timing::at(
            now,
            at_rate(number_of(time, "live")),
            at_rate(number_of(time, "lastObject")),
        ),
    })
}

pub(super) fn playing(body: &Value, now: Timestamp) -> Answer {
    body.get("state")?;

    Some(map_playing(body, now).into_iter().collect())
}
