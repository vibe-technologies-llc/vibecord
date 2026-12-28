use http::Method;
use serde_json::Value;
use vibecord_plugin_api::{Fetch, Timestamp};

use super::{Account, Answer, Kind, Playing, Timing, episode_number, joined, number_of, text_of};

const NAME: &str = "Jellyfin";
const TICKS_PER_MILLI: i64 = 10_000;

pub(super) fn request(account: &Account) -> Option<Fetch> {
    if account.token.is_empty() || account.username.is_empty() {
        return None;
    }

    Some(account.fetch(Method::GET, "/Sessions")?.header(
        "Authorization",
        format!("MediaBrowser Token=\"{}\"", account.token),
    ))
}

fn is_user(session: &Value, username: &str) -> bool {
    let id = text_of(session, "UserId").replace('-', "");

    text_of(session, "UserName").to_lowercase() == username.to_lowercase()
        || (!id.is_empty() && id.eq_ignore_ascii_case(&username.replace('-', "")))
}

fn item_playing(session: &Value, now: Timestamp) -> Option<Playing> {
    let item = session.get("NowPlayingItem")?;
    let state = session.get("PlayState")?;

    if state.get("IsPaused").and_then(Value::as_bool) != Some(false) {
        return None;
    }

    let kind = match (
        text_of(item, "Type").as_str(),
        text_of(item, "MediaType").as_str(),
    ) {
        ("AudioBook", _) => Kind::Audiobook,
        (_, "Audio") => Kind::Music,
        (_, "Video") => Kind::Video,
        _ => return None,
    };
    let title = text_of(item, "Name");
    let series = text_of(item, "SeriesName");
    let album = text_of(item, "Album");
    let artist = item
        .get("Artists")
        .and_then(|artists| artists.get(0))
        .and_then(Value::as_str)
        .map_or_else(|| text_of(item, "AlbumArtist"), str::to_owned);
    let year = number_of(item, "ProductionYear");
    let timing = Timing::at(
        now,
        number_of(state, "PositionTicks") / TICKS_PER_MILLI,
        number_of(item, "RunTimeTicks") / TICKS_PER_MILLI,
    );

    let (name, details, state, large_text) = match kind {
        Kind::Video if !series.is_empty() => {
            let number = episode_number(
                number_of(item, "ParentIndexNumber"),
                number_of(item, "IndexNumber"),
            );

            (
                series.clone(),
                series,
                joined(&[&number, &title]),
                String::new(),
            )
        }

        Kind::Video => {
            let released = if year > 0 {
                format!("({year})")
            } else {
                String::new()
            };

            (title.clone(), title, released, String::new())
        }

        _ => (NAME.to_owned(), title, artist, album),
    };

    Some(Playing {
        kind,
        name,
        details,
        state,
        large_text,
        image: None,
        timing,
    })
}

pub(super) fn playing(account: &Account, body: &Value, now: Timestamp) -> Answer {
    Some(
        body.as_array()?
            .iter()
            .filter(|session| is_user(session, &account.username))
            .filter_map(|session| item_playing(session, now))
            .collect(),
    )
}
