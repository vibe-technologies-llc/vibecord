use http::Method;
use serde_json::Value;
use vibecord_plugin_api::{Fetch, Timestamp};

use super::{Account, Answer, Kind, Playing, Timing, episode_number, joined, number_of, text_of};

const NAME: &str = "Plex";

pub(super) fn request(account: &Account) -> Option<Fetch> {
    if account.token.is_empty() || account.username.is_empty() {
        return None;
    }

    Some(
        account
            .fetch(Method::GET, "/status/sessions")?
            .header("Accept", "application/json")
            .header("X-Plex-Token", account.token.clone()),
    )
}

fn item_playing(item: &Value, now: Timestamp) -> Option<Playing> {
    if item.get("Player")?.get("state")?.as_str()? != "playing" {
        return None;
    }

    let kind = match text_of(item, "type").as_str() {
        "track" => Kind::Music,
        "movie" | "episode" | "clip" => Kind::Video,
        _ => return None,
    };
    let title = text_of(item, "title");
    let parent = text_of(item, "parentTitle");
    let grandparent = text_of(item, "grandparentTitle");
    let year = number_of(item, "year");
    let timing = Timing::at(
        now,
        number_of(item, "viewOffset"),
        number_of(item, "duration"),
    );

    let (name, details, state, large_text) = match text_of(item, "type").as_str() {
        "track" => {
            let artist = Some(text_of(item, "originalTitle"))
                .filter(|artist| !artist.is_empty())
                .unwrap_or(grandparent);

            (NAME.to_owned(), title, artist, parent)
        }

        "episode" if !grandparent.is_empty() => {
            let number = episode_number(number_of(item, "parentIndex"), number_of(item, "index"));

            (
                grandparent.clone(),
                grandparent,
                joined(&[&number, &title]),
                parent,
            )
        }

        _ => {
            let released = if year > 0 {
                format!("({year})")
            } else {
                String::new()
            };

            (title.clone(), title, released, String::new())
        }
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
    let container = body.get("MediaContainer")?;
    let username = account.username.to_lowercase();

    Some(
        container
            .get("Metadata")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter(|item| {
                item.get("User")
                    .is_some_and(|user| text_of(user, "title").to_lowercase() == username)
            })
            .filter_map(|item| item_playing(item, now))
            .collect(),
    )
}
