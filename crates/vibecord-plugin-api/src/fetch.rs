use std::time::Duration;

use http::Method;
use serde_json::Value;

pub const MAX_FETCHES_PER_ROUND: usize = 8;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FetchTarget {
    Discord { route: String },
    Web { url: String },
    Stored { key: String },
    Loopback { url: String },
    Server { url: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RawBody {
    pub content_type: String,
    pub data: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Fetch {
    pub tag: String,
    pub method: Method,
    pub target: FetchTarget,
    pub body: Option<Value>,
    pub raw: Option<RawBody>,
    pub store: Option<String>,
    pub headers: Vec<(String, String)>,
    pub follow_redirects: bool,
    pub timeout: Option<Duration>,
}

impl Fetch {
    pub fn discord(method: Method, route: impl Into<String>) -> Self {
        Self {
            tag: String::new(),
            method,
            target: FetchTarget::Discord {
                route: route.into(),
            },
            body: None,
            raw: None,
            store: None,
            headers: Vec::new(),
            follow_redirects: true,
            timeout: None,
        }
    }

    pub fn web(method: Method, url: impl Into<String>) -> Self {
        Self {
            tag: String::new(),
            method,
            target: FetchTarget::Web { url: url.into() },
            body: None,
            raw: None,
            store: None,
            headers: Vec::new(),
            follow_redirects: true,
            timeout: None,
        }
    }

    pub fn loopback(method: Method, url: impl Into<String>) -> Self {
        let mut fetch = Self::web(method, "");

        fetch.target = FetchTarget::Loopback { url: url.into() };
        fetch.follow_redirects = false;
        fetch
    }

    pub fn server(method: Method, url: impl Into<String>) -> Self {
        let mut fetch = Self::web(method, "");

        fetch.target = FetchTarget::Server { url: url.into() };
        fetch.follow_redirects = false;
        fetch
    }

    pub fn stored(method: Method, key: impl Into<String>) -> Self {
        Self {
            tag: String::new(),
            method,
            target: FetchTarget::Stored { key: key.into() },
            body: None,
            raw: None,
            store: None,
            headers: Vec::new(),
            follow_redirects: true,
            timeout: None,
        }
    }

    pub fn stored_as(mut self, key: impl Into<String>) -> Self {
        self.store = Some(key.into());
        self
    }

    pub fn tagged(mut self, tag: impl Into<String>) -> Self {
        self.tag = tag.into();
        self
    }

    pub fn json(mut self, body: Value) -> Self {
        self.body = Some(body);
        self.raw = None;
        self
    }

    pub fn bytes(mut self, content_type: impl Into<String>, data: Vec<u8>) -> Self {
        self.raw = Some(RawBody {
            content_type: content_type.into(),
            data,
        });
        self.body = None;
        self
    }

    pub fn header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers.push((name.into(), value.into()));
        self
    }

    pub fn within(mut self, timeout: Duration) -> Self {
        self.timeout = Some(timeout);
        self
    }

    pub fn without_redirects(mut self) -> Self {
        self.follow_redirects = false;
        self
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FetchResponse {
    pub status: u16,
    pub content_type: Option<String>,
    pub body: Vec<u8>,
}

impl FetchResponse {
    pub fn is_success(&self) -> bool {
        (200..300).contains(&self.status)
    }

    pub fn json(&self) -> Option<Value> {
        serde_json::from_slice(&self.body).ok()
    }

    pub fn text(&self) -> Option<&str> {
        std::str::from_utf8(&self.body).ok()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum FetchError {
    #[error("`{url}` is not an https URL vibecord can fetch")]
    InvalidUrl { url: String },
    #[error("`{url}` is not an http URL on this machine")]
    NotLoopback { url: String },
    #[error("`{route}` is not a Discord API route")]
    InvalidRoute { route: String },
    #[error("no Discord session is known to send this request with")]
    NoDiscordSession,
    #[error("connecting to {host} failed")]
    Connect { host: String },
    #[error("the HTTP exchange with {host} failed")]
    Exchange { host: String },
    #[error("{host} did not answer in time")]
    TimedOut { host: String },
    #[error("the answer from {host} is larger than {limit} bytes")]
    TooLarge { host: String, limit: usize },
    #[error("{host} redirected more than {limit} times")]
    TooManyRedirects { host: String, limit: usize },
    #[error("`{key}` is not a name a plugin's file can have")]
    InvalidStoreKey { key: String },
    #[error("no directory for plugins' files is set")]
    NoFileStore,
    #[error(
        "only web fetches can be stored, and stored files only read, written with bytes, or removed"
    )]
    UnsupportedStore,
    #[error("`{name}` is not a valid request header name")]
    InvalidHeaderName { name: String },
    #[error("the request header `{name}` has an invalid value")]
    InvalidHeaderValue { name: String },
    #[error("storing or reading the plugin's file `{key}` failed")]
    FileStore { key: String },
}

#[derive(Clone, Debug, PartialEq)]
pub struct Fetched {
    pub fetch: Fetch,
    pub result: Result<FetchResponse, FetchError>,
}

impl Fetched {
    pub fn tagged<'a>(fetched: &'a [Self], tag: &str) -> Option<&'a Self> {
        fetched.iter().find(|item| item.fetch.tag == tag)
    }

    pub fn response(&self) -> Option<&FetchResponse> {
        self.result.as_ref().ok()
    }

    pub fn success(&self) -> Option<&FetchResponse> {
        self.response().filter(|response| response.is_success())
    }

    pub fn success_json(&self) -> Option<Value> {
        self.success()?.json()
    }
}
