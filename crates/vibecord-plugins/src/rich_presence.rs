use http::Method;
use serde_json::{Map, Value, json};
use vibecord_plugin_api::{Effect, Fetch, Fetched, GatewayCommand, Opcode, Timestamp};

use crate::background;

pub const POLL_MILLIS: i64 = 30_000;
pub const CUSTOM_STATUS: u64 = 4;

const GENERATION_MARK: char = '#';
const MAX_FIELD_CHARS: usize = 128;

pub fn clipped(text: &str) -> String {
    text.trim().chars().take(MAX_FIELD_CHARS).collect()
}

pub fn external_asset(application_id: &str, image: &str) -> Fetch {
    Fetch::discord(
        Method::POST,
        format!("/applications/{application_id}/external-assets"),
    )
    .json(json!({ "urls": [image] }))
}

pub fn uploaded_asset(fetched: &Fetched) -> Option<(String, String)> {
    let answer = fetched.success_json()?;
    let first = answer.as_array()?.first()?;

    Some((
        first.get("url")?.as_str()?.to_owned(),
        format!("mp:{}", first.get("external_asset_path")?.as_str()?),
    ))
}

#[derive(Default)]
pub struct Polls {
    generation: u64,
    last: Option<Timestamp>,
    since: Option<Timestamp>,
}

impl Polls {
    pub fn restart(&mut self) {
        self.generation += 1;
        self.last = None;
        self.since = None;
    }

    pub fn begin(&mut self, now: Timestamp, every: i64) -> bool {
        let due = self
            .last
            .is_none_or(|last| now.unix_millis - last.unix_millis >= every);

        let polling = self
            .since
            .is_some_and(|since| background::in_flight(since, now));

        if polling || !due {
            return false;
        }

        self.since = Some(now);
        self.last = Some(now);

        true
    }

    pub fn answered(&mut self) {
        self.since = None;
    }

    pub fn tag(&self, tag: &str) -> String {
        format!("{tag}{GENERATION_MARK}{}", self.generation)
    }

    pub fn current_tag<'a>(&self, tagged: &'a str) -> Option<&'a str> {
        let (tag, generation) = tagged.rsplit_once(GENERATION_MARK)?;

        (generation.parse() == Ok(self.generation)).then_some(tag)
    }
}

#[derive(Default)]
pub struct OwnPresence {
    base: Option<Map<String, Value>>,
    shown: bool,
}

impl OwnPresence {
    pub fn others(&self) -> &[Value] {
        self.base
            .as_ref()
            .and_then(|base| base.get("activities"))
            .and_then(Value::as_array)
            .map_or(&[][..], Vec::as_slice)
    }

    pub fn is_shown(&self) -> bool {
        self.shown
    }

    pub fn remember(&mut self, presence: &Value, is_own: impl Fn(&Value) -> bool) {
        let Some(mut base) = presence.as_object().cloned() else {
            return;
        };

        if let Some(activities) = base.get_mut("activities").and_then(Value::as_array_mut) {
            activities.retain(|activity| !is_own(activity));
        }

        self.base = Some(base);
    }

    pub fn learn_ready(&mut self, ready: &Value, is_own: impl Fn(&Value) -> bool) {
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

            self.remember(
                &json!({
                    "status": status,
                    "since": 0,
                    "activities": activities,
                    "afk": false,
                }),
                is_own,
            );
        }
    }

    fn with(&self, activity: Option<Value>) -> Option<Value> {
        let mut presence = self.base.clone()?;

        let mut activities: Vec<Value> = self.others().to_vec();

        activities.extend(activity);
        presence.insert("activities".into(), Value::Array(activities));

        Some(Value::Object(presence))
    }

    pub fn rewrite(&mut self, presence: &mut Value, activity: Option<Value>) {
        let showing = activity.is_some();

        if let Some(rebuilt) = self.with(activity) {
            self.shown = showing;
            *presence = rebuilt;
        }
    }

    pub fn update(&mut self, activity: Option<Value>) -> Option<Effect> {
        let showing = activity.is_some();

        if !showing && !self.shown {
            return None;
        }

        let data = self.with(activity)?;

        self.shown = showing;

        Some(Effect::Gateway(GatewayCommand {
            op: Opcode::PRESENCE_UPDATE,
            data,
        }))
    }
}
