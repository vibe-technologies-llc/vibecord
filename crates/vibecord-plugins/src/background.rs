use vibecord_plugin_api::{Effect, Fetch, Fetched, Timestamp};

const FETCHES_PER_EFFECT: usize = 8;
const TOO_MANY_REQUESTS: u16 = 429;
const FIRST_SERVER_ERROR: u16 = 500;
const IN_FLIGHT_MILLIS: i64 = 60_000;

pub fn queue(effects: &mut Vec<Effect>, fetches: Vec<Fetch>) {
    for chunk in fetches.chunks(FETCHES_PER_EFFECT) {
        effects.push(Effect::Fetch(chunk.to_vec()));
    }
}

pub fn retry_later(fetched: &Fetched) -> bool {
    match fetched.response() {
        Some(response) => {
            response.status == TOO_MANY_REQUESTS || response.status >= FIRST_SERVER_ERROR
        }

        None => true,
    }
}

pub fn in_flight(since: Timestamp, now: Timestamp) -> bool {
    (now.unix_millis - since.unix_millis).abs() < IN_FLIGHT_MILLIS
}
