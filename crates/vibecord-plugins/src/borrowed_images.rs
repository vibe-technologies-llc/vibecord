use http::Method;
use vibecord_plugin_api::{Fetch, FetchTarget, Fetched, RequestFlow, SyntheticResponse, Timestamp};

use crate::background;

pub const HASH_LENGTH: usize = 32;
pub const ANIMATED_PREFIX: &str = "a_";
const IMAGE_TAG: &str = "image";
const FALLBACK_TYPE: &str = "image/png";
const MAX_LISTING_BYTES: usize = 12 * 1024 * 1024;
const MAX_URL_LENGTH: usize = 512;
const REFRESH_MILLIS: i64 = 24 * 60 * 60 * 1000;
const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;

pub struct Listing<T> {
    tag: &'static str,
    url: String,
    entries: Option<T>,
    loaded_at: Option<Timestamp>,
    loading_since: Option<Timestamp>,
}

impl<T> Listing<T> {
    pub fn new(tag: &'static str, url: &str) -> Self {
        Self {
            tag,
            url: url.to_owned(),
            entries: None,
            loaded_at: None,
            loading_since: None,
        }
    }

    pub fn point_at(&mut self, url: &str) {
        if url != self.url {
            *self = Self::new(self.tag, url);
        }
    }

    pub fn entries(&self) -> Option<&T> {
        self.entries.as_ref()
    }

    pub fn due(&mut self, now: Timestamp) -> Option<Fetch> {
        let loading = self
            .loading_since
            .is_some_and(|since| background::in_flight(since, now));
        let fresh = self
            .loaded_at
            .is_some_and(|at| (now.unix_millis - at.unix_millis).abs() < REFRESH_MILLIS);

        if loading || fresh {
            return None;
        }

        self.loading_since = Some(now);

        Some(Fetch::web(Method::GET, self.url.clone()).tagged(self.tag))
    }

    pub fn settle(
        &mut self,
        now: Timestamp,
        fetched: &[Fetched],
        parse: impl FnOnce(&[u8]) -> Option<T>,
    ) {
        let Some(answer) = Fetched::tagged(fetched, self.tag).filter(
            |answer| matches!(&answer.fetch.target, FetchTarget::Web { url } if *url == self.url),
        ) else {
            return;
        };

        let parsed = answer
            .success()
            .filter(|response| response.body.len() <= MAX_LISTING_BYTES)
            .and_then(|response| parse(&response.body));

        if parsed.is_some() {
            self.entries = parsed;
        }

        if self.entries.is_some() {
            self.loading_since = None;
            self.loaded_at = Some(now);
        } else {
            self.loading_since = Some(now);
        }
    }
}

pub fn is_listable_url(url: &str) -> bool {
    url.len() <= MAX_URL_LENGTH && url.starts_with("https://")
}

pub fn padded_hash(mark: &str, value: u64) -> String {
    format!("{mark}{value:0width$x}", width = HASH_LENGTH - mark.len())
}

pub fn digest_hash(mark: &str, text: &str) -> String {
    let digest = text.bytes().fold(FNV_OFFSET, |digest, byte| {
        (digest ^ u64::from(byte)).wrapping_mul(FNV_PRIME)
    });

    padded_hash(mark, digest)
}

pub fn made_up_file<'a>(file: &'a str, mark: &str) -> Option<&'a str> {
    let hash = file.split_once('.').map_or(file, |(hash, _)| hash);
    let bare = hash.strip_prefix(ANIMATED_PREFIX).unwrap_or(hash);

    (bare.len() == HASH_LENGTH && bare.starts_with(mark)).then_some(hash)
}

pub fn fetch_image(url: String) -> RequestFlow {
    RequestFlow::Fetch(vec![Fetch::web(Method::GET, url).tagged(IMAGE_TAG)])
}

pub fn answer_image(fetched: &[Fetched]) -> RequestFlow {
    let image = Fetched::tagged(fetched, IMAGE_TAG)
        .and_then(Fetched::response)
        .filter(|response| response.is_success() && !response.body.is_empty());

    match image {
        Some(image) => RequestFlow::Respond(SyntheticResponse::bytes(
            200,
            image.content_type.as_deref().unwrap_or(FALLBACK_TYPE),
            image.body.clone(),
        )),
        None => RequestFlow::Forward,
    }
}

#[cfg(test)]
mod tests {
    use vibecord_plugin_api::FetchResponse;

    use super::*;
    use crate::testing::NOW;

    fn answered(fetch: Fetch, status: u16, body: &[u8]) -> [Fetched; 1] {
        [Fetched {
            fetch,
            result: Ok(FetchResponse {
                status,
                content_type: None,
                body: body.to_vec(),
            }),
        }]
    }

    fn after(millis: i64) -> Timestamp {
        Timestamp::from_unix_millis(NOW.unix_millis + millis)
    }

    fn parse(bytes: &[u8]) -> Option<usize> {
        (bytes != b"bad").then_some(bytes.len())
    }

    #[test]
    fn a_listing_is_refreshed_daily_and_kept_when_that_fails() {
        let mut listing: Listing<usize> = Listing::new("list", "https://a.example/list");

        let first = listing.due(NOW).unwrap();

        listing.settle(NOW, &answered(first, 200, b"four"), parse);

        assert_eq!(listing.entries(), Some(&4));
        assert_eq!(listing.due(after(REFRESH_MILLIS - 1)), None);

        let again = listing.due(after(REFRESH_MILLIS)).unwrap();

        listing.settle(after(REFRESH_MILLIS), &answered(again, 500, b""), parse);

        assert_eq!(listing.entries(), Some(&4));
        assert_eq!(listing.due(after(REFRESH_MILLIS + 1)), None);
    }

    #[test]
    fn oversized_or_stale_answers_are_not_taken() {
        let mut listing: Listing<usize> = Listing::new("list", "https://a.example/list");

        let fetch = listing.due(NOW).unwrap();
        let huge = vec![b'a'; MAX_LISTING_BYTES + 1];

        listing.settle(NOW, &answered(fetch.clone(), 200, &huge), parse);

        assert_eq!(listing.entries(), None);
        assert_eq!(listing.due(after(1)), None);
        assert!(listing.due(after(60_000)).is_some());

        listing.point_at("https://b.example/list");
        listing.settle(NOW, &answered(fetch, 200, b"old"), parse);

        assert_eq!(listing.entries(), None);
        assert!(listing.due(NOW).is_some());
    }

    #[test]
    fn made_up_hashes_are_told_apart_by_their_mark() {
        let hash = digest_hash("abcd", "https://a.example/1.gif");

        assert_eq!(hash.len(), HASH_LENGTH);
        assert_eq!(hash, digest_hash("abcd", "https://a.example/1.gif"));
        assert_eq!(made_up_file(&format!("{hash}.png"), "abcd"), Some(&*hash));
        assert!(made_up_file(&format!("a_{hash}.gif"), "abcd").is_some());
        assert_eq!(made_up_file(&hash, "ffff"), None);
        assert_eq!(made_up_file("abcd.png", "abcd"), None);
        assert!(!is_listable_url("http://a.example"));
    }
}
