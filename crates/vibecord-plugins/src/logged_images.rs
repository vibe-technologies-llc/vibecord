use std::collections::{HashMap, VecDeque};

use http::Method;
use serde_json::{Value, json};
use vibecord_plugin_api::{Fetch, Fetched, RequestHead, Snowflake, SyntheticResponse, Timestamp};
use vibecord_surface::Surface;

use crate::background;

const SAVE_TAG: &str = "save-image";
const SERVE_TAG: &str = "serve-image";
const BYTES_PER_MEGABYTE: u64 = 1024 * 1024;
const ATTACHMENT_ROUTE: &str = "/attachments/";
const IMAGE_EXTENSIONS: &[&str] = &["png", "jpg", "jpeg", "gif", "webp", "avif"];
const FALLBACK_TYPE: &str = "application/octet-stream";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Keep {
    pub everything: bool,
    pub limit: u64,
}

impl Keep {
    pub fn new(everything: bool, megabytes: i64) -> Self {
        Self {
            everything,
            limit: bytes_of(megabytes),
        }
    }
}

fn bytes_of(megabytes: i64) -> u64 {
    u64::try_from(megabytes)
        .unwrap_or(0)
        .saturating_mul(BYTES_PER_MEGABYTE)
}

#[derive(Clone, Debug, PartialEq)]
struct Saved {
    message: Snowflake,
    size: u64,
    content_type: String,
}

impl Saved {
    fn of(message: Snowflake, attachment: &Value, keep: Keep) -> Option<(Snowflake, String, Self)> {
        let id = Snowflake::field(attachment, "id")?;
        let url = attachment.get("url").and_then(Value::as_str)?;
        let size = attachment.get("size").and_then(Value::as_u64)?;
        let named = attachment
            .get("filename")
            .and_then(Value::as_str)
            .and_then(|name| name.rsplit_once('.'))
            .map(|(_, extension)| extension.to_ascii_lowercase());
        let content_type = attachment
            .get("content_type")
            .and_then(Value::as_str)
            .map(str::to_owned);

        let is_image = content_type.as_deref().map_or_else(
            || {
                named
                    .as_deref()
                    .is_some_and(|extension| IMAGE_EXTENSIONS.contains(&extension))
            },
            |kind| kind.starts_with("image/"),
        );

        ((keep.everything || is_image) && (1..=keep.limit).contains(&size)).then(|| {
            (
                id,
                url.to_owned(),
                Self {
                    message,
                    size,
                    content_type: content_type.unwrap_or_else(|| FALLBACK_TYPE.to_owned()),
                },
            )
        })
    }
}

pub struct LoggedImages {
    enabled: bool,
    capacity: u64,
    keep: Keep,
    hosts: [String; 2],
    saved: HashMap<Snowflake, Saved>,
    order: VecDeque<Snowflake>,
    total: u64,
    saving: HashMap<Snowflake, (Saved, Timestamp)>,
}

impl LoggedImages {
    pub fn new(surface: &Surface) -> Self {
        Self {
            enabled: false,
            capacity: 0,
            keep: Keep {
                everything: false,
                limit: 0,
            },
            hosts: [surface.media.cdn.clone(), surface.media.media_proxy.clone()],
            saved: HashMap::new(),
            order: VecDeque::new(),
            total: 0,
            saving: HashMap::new(),
        }
    }

    pub fn configure(
        &mut self,
        enabled: bool,
        megabytes: i64,
        keep: Keep,
        is_kept: impl Fn(Snowflake) -> bool,
    ) -> Vec<Fetch> {
        self.enabled = enabled;
        self.capacity = bytes_of(megabytes);
        self.keep = keep;

        self.evict(is_kept)
    }

    pub fn intercept_hosts(&self) -> Vec<String> {
        if self.enabled {
            self.hosts.to_vec()
        } else {
            Vec::new()
        }
    }

    pub fn save(&mut self, message: &Value, now: Timestamp) -> Vec<Fetch> {
        let Some(id) = Snowflake::field(message, "id").filter(|_| self.enabled) else {
            return Vec::new();
        };

        self.saving
            .retain(|_, (_, since)| background::in_flight(*since, now));

        let attachments = message
            .get("attachments")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|attachment| Saved::of(id, attachment, self.keep));

        let mut fetches = Vec::new();

        for (attachment, url, saved) in attachments {
            let known =
                self.saved.contains_key(&attachment) || self.saving.contains_key(&attachment);

            if known || saved.size > self.capacity {
                continue;
            }

            fetches.push(
                Fetch::web(Method::GET, url)
                    .stored_as(attachment.to_string())
                    .tagged(format!("{SAVE_TAG}:{attachment}")),
            );
            self.saving.insert(attachment, (saved, now));
        }

        fetches
    }

    pub fn on_saved(
        &mut self,
        fetched: &[Fetched],
        is_kept: impl Fn(Snowflake) -> bool,
    ) -> Option<Vec<Fetch>> {
        let mut changed = false;

        for item in fetched {
            let Some(attachment) = item
                .fetch
                .tag
                .strip_prefix(SAVE_TAG)
                .and_then(|rest| rest.strip_prefix(':'))
                .and_then(|id| id.parse().ok())
            else {
                continue;
            };
            let Some((saved, _)) = self.saving.remove(&attachment) else {
                continue;
            };

            if item
                .response()
                .is_some_and(|response| response.is_success())
            {
                self.total += saved.size;
                self.saved.insert(attachment, saved);
                self.order.push_back(attachment);
                changed = true;
            }
        }

        changed.then(|| self.evict(is_kept))
    }

    fn evict(&mut self, is_kept: impl Fn(Snowflake) -> bool) -> Vec<Fetch> {
        let mut removed = Vec::new();

        while self.total > self.capacity && !self.order.is_empty() {
            let unkept = self.order.iter().position(|attachment| {
                self.saved
                    .get(attachment)
                    .is_some_and(|saved| !is_kept(saved.message))
            });

            let Some(attachment) = self.order.remove(unkept.unwrap_or(0)) else {
                break;
            };

            if let Some(saved) = self.saved.remove(&attachment) {
                self.total = self.total.saturating_sub(saved.size);
            }

            removed.push(Fetch::stored(Method::DELETE, attachment.to_string()));
        }

        removed
    }

    pub fn forget_message(&mut self, message: Snowflake) -> Vec<Fetch> {
        let attachments: Vec<Snowflake> = self
            .saved
            .iter()
            .filter(|(_, saved)| saved.message == message)
            .map(|(attachment, _)| *attachment)
            .collect();

        attachments
            .into_iter()
            .map(|attachment| {
                if let Some(saved) = self.saved.remove(&attachment) {
                    self.total = self.total.saturating_sub(saved.size);
                }

                self.order.retain(|kept| *kept != attachment);

                Fetch::stored(Method::DELETE, attachment.to_string())
            })
            .collect()
    }

    pub fn forget_all(&mut self) -> Vec<Fetch> {
        let attachments: Vec<Snowflake> = self.order.drain(..).collect();

        self.saved.clear();
        self.total = 0;

        attachments
            .into_iter()
            .map(|attachment| Fetch::stored(Method::DELETE, attachment.to_string()))
            .collect()
    }

    fn requested(&self, head: &RequestHead) -> Option<(Snowflake, &Saved)> {
        if head.method != Method::GET || !self.hosts.contains(&head.host) {
            return None;
        }

        let mut parts = head.path.strip_prefix(ATTACHMENT_ROUTE)?.split('/');

        let _channel: Snowflake = parts.next()?.parse().ok()?;
        let attachment: Snowflake = parts.next()?.parse().ok()?;

        parts.next()?;

        self.saved.get(&attachment).map(|saved| (attachment, saved))
    }

    pub fn wants_request(
        &self,
        head: &RequestHead,
        is_deleted: impl Fn(Snowflake) -> bool,
    ) -> bool {
        self.requested(head)
            .is_some_and(|(_, saved)| is_deleted(saved.message))
    }

    pub fn serve(&self, head: &RequestHead) -> Option<Fetch> {
        self.requested(head).map(|(attachment, _)| {
            Fetch::stored(Method::GET, attachment.to_string()).tagged(SERVE_TAG)
        })
    }

    pub fn answer(&self, head: &RequestHead, fetched: &[Fetched]) -> Option<SyntheticResponse> {
        let (_, saved) = self.requested(head)?;
        let response = Fetched::tagged(fetched, SERVE_TAG)?
            .response()
            .filter(|response| response.is_success() && !response.body.is_empty())?;

        Some(SyntheticResponse::bytes(
            200,
            saved.content_type.clone(),
            response.body.clone(),
        ))
    }

    pub fn to_json(&self) -> Value {
        Value::Array(
            self.order
                .iter()
                .filter_map(|attachment| {
                    let saved = self.saved.get(attachment)?;

                    Some(json!({
                        "id": attachment.json(),
                        "message_id": saved.message.json(),
                        "size": saved.size,
                        "content_type": saved.content_type,
                    }))
                })
                .collect(),
        )
    }

    pub fn restore(&mut self, saved: Option<&Value>) {
        self.saved.clear();
        self.order.clear();
        self.total = 0;

        for entry in saved.and_then(Value::as_array).into_iter().flatten() {
            let image = (|| {
                Some((
                    Snowflake::field(entry, "id")?,
                    Saved {
                        message: Snowflake::field(entry, "message_id")?,
                        size: entry.get("size")?.as_u64()?,
                        content_type: entry.get("content_type")?.as_str()?.to_owned(),
                    },
                ))
            })();

            if let Some((attachment, saved)) = image
                && !self.saved.contains_key(&attachment)
            {
                self.total += saved.size;
                self.saved.insert(attachment, saved);
                self.order.push_back(attachment);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use vibecord_plugin_api::{FetchResponse, FetchTarget};

    use super::*;
    use crate::testing::NOW;

    const IMAGES: Keep = Keep {
        everything: false,
        limit: 16 * BYTES_PER_MEGABYTE,
    };

    fn images(megabytes: i64) -> LoggedImages {
        let mut images = LoggedImages::new(&Surface::default());

        images.configure(true, megabytes, IMAGES, |_| false);
        images
    }

    fn message(id: u64, attachments: Value) -> Value {
        json!({ "id": id.to_string(), "channel_id": "40", "attachments": attachments })
    }

    fn image(id: u64, size: u64) -> Value {
        json!({
            "id": id.to_string(),
            "filename": "cat.png",
            "size": size,
            "url": format!("https://cdn.discordapp.com/attachments/40/{id}/cat.png?ex=1"),
            "content_type": "image/png",
        })
    }

    fn done(fetch: &Fetch) -> Fetched {
        Fetched {
            fetch: fetch.clone(),
            result: Ok(FetchResponse {
                status: 200,
                content_type: Some("image/png".into()),
                body: Vec::new(),
            }),
        }
    }

    fn get(host: &str, path: &str) -> RequestHead {
        RequestHead {
            method: Method::GET,
            host: host.into(),
            path: path.into(),
            query: Some("width=300&height=200&format=webp".into()),
        }
    }

    #[test]
    fn only_images_that_fit_are_saved_once() {
        let mut images = images(1);
        let text = json!({ "id": "3", "filename": "notes.txt", "size": 10, "url": "https://cdn.discordapp.com/x", "content_type": "text/plain" });
        let untyped = json!({ "id": "4", "filename": "photo.JPG", "size": 10, "url": "https://cdn.discordapp.com/y" });

        let fetches = images.save(
            &message(
                50,
                json!([
                    image(1, 100),
                    image(2, 2 * BYTES_PER_MEGABYTE),
                    text,
                    untyped
                ]),
            ),
            NOW,
        );

        assert_eq!(fetches.len(), 2);
        assert_eq!(fetches[0].store.as_deref(), Some("1"));
        assert_eq!(
            fetches[0].target,
            FetchTarget::Web {
                url: "https://cdn.discordapp.com/attachments/40/1/cat.png?ex=1".into()
            }
        );
        assert_eq!(fetches[1].store.as_deref(), Some("4"));
        assert!(
            images
                .save(&message(50, json!([image(1, 100)])), NOW)
                .is_empty()
        );

        let mut off = LoggedImages::new(&Surface::default());

        assert!(
            off.save(&message(50, json!([image(1, 100)])), NOW)
                .is_empty()
        );
        assert!(off.intercept_hosts().is_empty());
    }

    #[test]
    fn the_oldest_images_not_kept_by_the_log_go_first() {
        let mut images = images(1);
        let half = BYTES_PER_MEGABYTE / 2;

        for (message, attachment) in [(50, 1), (51, 2), (52, 3)] {
            let fetches = images.save(&message_of(message, attachment, half), NOW);
            let removed = images.on_saved(&[done(&fetches[0])], |message| message == Snowflake(50));

            if attachment == 3 {
                assert_eq!(removed, Some(vec![Fetch::stored(Method::DELETE, "2")]));
            }
        }

        assert_eq!(
            images.to_json(),
            json!([
                { "id": "1", "message_id": "50", "size": half, "content_type": "image/png" },
                { "id": "3", "message_id": "52", "size": half, "content_type": "image/png" },
            ])
        );

        let mut relaunched = LoggedImages::new(&Surface::default());

        relaunched.configure(true, 1, IMAGES, |_| false);
        relaunched.restore(Some(&images.to_json()));

        assert_eq!(relaunched.to_json(), images.to_json());
        assert_eq!(
            relaunched.forget_message(Snowflake(52)),
            vec![Fetch::stored(Method::DELETE, "3")]
        );
    }

    #[test]
    fn other_attachments_are_saved_only_when_asked_and_within_the_limit() {
        let mut everything = images(64);

        everything.configure(true, 64, Keep::new(true, 1), |_| false);

        let text = |id: &str, size: u64| json!({ "id": id, "filename": "notes.txt", "size": size, "url": "https://cdn.discordapp.com/x", "content_type": "text/plain" });
        let fetches = everything.save(
            &message(
                50,
                json!([text("3", 10), text("4", 2 * BYTES_PER_MEGABYTE)]),
            ),
            NOW,
        );

        assert_eq!(fetches.len(), 1);
        assert_eq!(fetches[0].store.as_deref(), Some("3"));
    }

    #[test]
    fn a_smaller_cap_evicts_at_once() {
        let mut images = images(2);
        let half = BYTES_PER_MEGABYTE / 2;

        for (message, attachment) in [(50, 1), (51, 2), (52, 3)] {
            let fetches = images.save(&message_of(message, attachment, half), NOW);

            images.on_saved(&[done(&fetches[0])], |_| false);
        }

        let removed = images.configure(true, 1, IMAGES, |message| message == Snowflake(50));

        assert_eq!(removed, vec![Fetch::stored(Method::DELETE, "2")]);
        assert_eq!(images.to_json().as_array().map(Vec::len), Some(2));
    }

    fn message_of(message: u64, attachment: u64, size: u64) -> Value {
        self::message(message, json!([image(attachment, size)]))
    }

    #[test]
    fn deleted_messages_get_their_images_from_disk() {
        let mut images = images(10);

        let fetches = images.save(&message_of(50, 1, 100), NOW);

        images.on_saved(&[done(&fetches[0])], |_| false);

        let proxied = get("media.discordapp.net", "/attachments/40/1/cat.png");
        let direct = get("cdn.discordapp.com", "/attachments/40/1/cat.png");
        let unknown = get("cdn.discordapp.com", "/attachments/40/9/cat.png");

        assert!(images.wants_request(&proxied, |message| message == Snowflake(50)));
        assert!(images.wants_request(&direct, |message| message == Snowflake(50)));
        assert!(!images.wants_request(&direct, |_| false));
        assert!(!images.wants_request(&unknown, |_| true));
        assert!(!images.wants_request(&get("cdn.discordapp.com", "/attachments/40/1"), |_| true));

        let serve = images.serve(&proxied).unwrap();

        assert_eq!(serve, Fetch::stored(Method::GET, "1").tagged(SERVE_TAG));

        let read = Fetched {
            fetch: serve,
            result: Ok(FetchResponse {
                status: 200,
                content_type: None,
                body: vec![0x89, b'P'],
            }),
        };

        assert_eq!(
            images.answer(&proxied, &[read]),
            Some(SyntheticResponse::bytes(200, "image/png", vec![0x89, b'P']))
        );
    }
}
