use http::Method;
use serde_json::Value;
use vibecord_plugin_api::{Fetch, Fetched, Timestamp};

use super::{Account, Answer, Kind, Playing, Timing, number_of, text_of};
use crate::encoding::percent_encode;

const NAME: &str = "stats.fm";
const API: &str = "https://api.stats.fm/api/v1";
const NOT_FOUND: u16 = 404;
const MISSING_ART: &str = "2a96cbd8b46e442fc41c2b86b821562f";

pub(super) fn request(account: &Account) -> Option<Fetch> {
    if account.username.is_empty() {
        return None;
    }

    let user = percent_encode(&account.username);

    Some(Fetch::web(
        Method::GET,
        format!("{API}/users/{user}/streams/current"),
    ))
}

pub(super) fn says_nothing_plays(fetched: &Fetched) -> bool {
    fetched
        .response()
        .is_some_and(|response| response.status == NOT_FOUND)
}

fn public_image(url: &str) -> bool {
    url.starts_with("https://") && !url.contains(['?', '@']) && !url.contains(MISSING_ART)
}

fn item_playing(item: &Value, now: Timestamp) -> Option<Playing> {
    if item.get("isPlaying").and_then(Value::as_bool) == Some(false) {
        return None;
    }

    let track = item.get("track")?;
    let album = track.get("albums").and_then(|albums| albums.get(0));
    let artists = track
        .get("artists")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|artist| text_of(artist, "name"))
        .filter(|name| !name.is_empty())
        .collect::<Vec<_>>()
        .join(", ");
    let image = album
        .map(|album| text_of(album, "image"))
        .filter(|url| public_image(url));
    let timing = item.get("progressMs").and_then(|_| {
        Timing::at(
            now,
            number_of(item, "progressMs"),
            number_of(track, "durationMs"),
        )
    });

    Some(Playing {
        kind: Kind::Music,
        name: NAME.to_owned(),
        details: text_of(track, "name"),
        state: artists,
        large_text: album
            .map(|album| text_of(album, "name"))
            .unwrap_or_default(),
        image,
        timing,
    })
}

pub(super) fn playing(body: &Value, now: Timestamp) -> Answer {
    Some(
        body.get("item")
            .and_then(|item| item_playing(item, now))
            .into_iter()
            .collect(),
    )
}
