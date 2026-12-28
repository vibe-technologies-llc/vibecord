use std::fmt::Write;

use http::Method;
use md5::{Digest, Md5};
use serde_json::Value;
use vibecord_plugin_api::{Fetch, Timestamp};

use super::{Account, Answer, Kind, Playing, Timing, number_of, text_of};
use crate::encoding::percent_encode;

const NAME: &str = "Navidrome";
const FORM_TYPE: &str = "application/x-www-form-urlencoded";
const API_VERSION: &str = "1.16.1";
const CLIENT: &str = "vibecord";
const SALT_LENGTH: usize = 16;
const NOT_PLAYING: &[&str] = &["paused", "stopped"];

fn token(password: &str, salt: &str) -> String {
    Md5::digest(format!("{password}{salt}"))
        .iter()
        .fold(String::new(), |mut hex, byte| {
            let _ = write!(hex, "{byte:02x}");

            hex
        })
}

pub(super) fn request(account: &Account) -> Option<Fetch> {
    if account.password.is_empty() || account.username.is_empty() {
        return None;
    }

    let fetch = account.fetch(Method::POST, "/rest/getNowPlaying")?;
    let salt: String = std::iter::repeat_with(fastrand::alphanumeric)
        .take(SALT_LENGTH)
        .collect();
    let form = format!(
        "u={}&t={}&s={salt}&v={API_VERSION}&c={CLIENT}&f=json",
        percent_encode(&account.username),
        token(&account.password, &salt),
    );

    Some(fetch.bytes(FORM_TYPE, form.into_bytes()))
}

fn entry_playing(entry: &Value, now: Timestamp) -> Option<Playing> {
    if NOT_PLAYING.contains(&text_of(entry, "state").as_str()) {
        return None;
    }

    let position = number_of(entry, "positionMs");
    let duration = number_of(entry, "duration") * 1000;

    let timing = Timing::at(now, position, duration).filter(|_| position > 0);

    Some(Playing {
        kind: Kind::Music,
        name: NAME.to_owned(),
        details: text_of(entry, "title"),
        state: text_of(entry, "artist"),
        large_text: text_of(entry, "album"),
        image: None,
        timing,
    })
}

pub(super) fn playing(account: &Account, body: &Value, now: Timestamp) -> Answer {
    let response = body.get("subsonic-response")?;

    if response.get("status")?.as_str()? != "ok" {
        return None;
    }

    let username = account.username.to_lowercase();

    Some(
        response
            .get("nowPlaying")
            .and_then(|now_playing| now_playing.get("entry"))
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter(|entry| text_of(entry, "username").to_lowercase() == username)
            .filter_map(|entry| entry_playing(entry, now))
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_token_is_the_md5_of_password_and_salt() {
        assert_eq!(
            token("sesame", "c19b2d"),
            "26719a1196d2a940705a59634eb18eab"
        );
    }
}
