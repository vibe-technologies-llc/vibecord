use http::Method;
use serde_json::Value;
use vibecord_plugin_api::{Fetch, Timestamp};

use super::{Account, Answer, Kind, Playing, Timing, joined, text_of};

const NAME: &str = "AudioBookShelf";
const SESSIONS: &str = "/api/me/listening-sessions?itemsPerPage=1";
const FRESH_MILLIS: i64 = 45_000;

pub(super) fn request(account: &Account) -> Option<Fetch> {
    if account.token.is_empty() {
        return None;
    }

    Some(
        account
            .fetch(Method::GET, SESSIONS)?
            .header("Authorization", format!("Bearer {}", account.token)),
    )
}

fn seconds_as_millis(object: &Value, key: &str) -> i64 {
    object
        .get(key)
        .and_then(Value::as_f64)
        .map_or(0, |seconds| (seconds * 1000.0) as i64)
}

fn session_playing(session: &Value, now: Timestamp) -> Option<Playing> {
    let updated = session.get("updatedAt")?.as_i64()?;

    if now.unix_millis - updated > FRESH_MILLIS {
        return None;
    }

    let title = text_of(session, "displayTitle");
    let author = text_of(session, "displayAuthor");
    let series = session
        .get("mediaMetadata")
        .and_then(|metadata| metadata.get("series")?.get(0))
        .map(|series| text_of(series, "name"))
        .unwrap_or_default();
    let timing = Timing::at(
        Timestamp::from_unix_millis(updated),
        seconds_as_millis(session, "currentTime"),
        seconds_as_millis(session, "duration"),
    )
    .filter(|timing| timing.end > now.unix_millis);

    Some(Playing {
        kind: Kind::Audiobook,
        name: NAME.to_owned(),
        details: title,
        state: joined(&[&series, &author]),
        large_text: series,
        image: None,
        timing,
    })
}

pub(super) fn playing(body: &Value, now: Timestamp) -> Answer {
    Some(
        body.get("sessions")?
            .as_array()?
            .first()
            .and_then(|session| session_playing(session, now))
            .into_iter()
            .collect(),
    )
}
