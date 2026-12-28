use std::{
    fs, io,
    net::{Ipv4Addr, Ipv6Addr},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use bytes::Bytes;
use futures_util::future::join_all;
use http::{HeaderMap, HeaderValue, Request, Response, header};
use http_body_util::{BodyExt, Full, Limited};
use hyper::{body::Incoming, client::conn::http1 as client_http1};
use hyper_util::rt::TokioIo;
use rustls::pki_types::ServerName;
use serde_json::Value;
use tokio::{
    io::{AsyncRead, AsyncWrite},
    net::TcpStream,
    time::timeout,
};
use tokio_rustls::client::TlsStream;
use tracing::debug;
use vibecord_plugin_api::{
    Fetch, FetchError, FetchResponse, FetchTarget, Fetched, RawBody, RequestHead, Snowflake,
};

use crate::{ProxyError, Shared, Upstream};

const TARGET_WINDOW: u8 = 3;
const FETCH_TIMEOUT: Duration = Duration::from_secs(20);
const COMMAND_FETCH_CEILING: Duration = Duration::from_secs(300);
const FETCH_BODY_LIMIT: usize = 16 * 1024 * 1024;
pub(crate) const USER_AGENT: &str = concat!("vibecord/", env!("CARGO_PKG_VERSION"));
const JSON: &str = "application/json";
const HTTPS_SCHEME: &str = "https://";
const HTTP_SCHEME: &str = "http://";
const HTTP_PORT: u16 = 80;
const LOOPBACK_NAMES: &[&str] = &["localhost", "127.0.0.1", "[::1]"];
const MAX_REDIRECTS: usize = 5;
const REDIRECTS: [u16; 5] = [301, 302, 303, 307, 308];
const SEE_OTHER: u16 = 303;
const MAX_KEY_LENGTH: usize = 128;

fn limit_of(fetch: &Fetch, ceiling: Duration) -> Duration {
    fetch.timeout.unwrap_or(FETCH_TIMEOUT).min(ceiling)
}

pub(crate) fn target_query(message: Snowflake) -> String {
    format!("around={message}&limit={TARGET_WINDOW}")
}

pub(crate) fn target_in(page: Vec<Value>, message: Snowflake) -> Option<Value> {
    page.into_iter()
        .find(|candidate| Snowflake::field(candidate, "id") == Some(message))
}
const PARTIAL_SUFFIX: &str = ".part";
const OK: u16 = 200;
const NO_CONTENT: u16 = 204;
const NOT_FOUND: u16 = 404;

fn is_store_key(key: &str) -> bool {
    (1..=MAX_KEY_LENGTH).contains(&key.len())
        && !key.starts_with('.')
        && !key.ends_with(PARTIAL_SUFFIX)
        && key
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
}

fn write_file(directory: &Path, key: &str, body: &[u8]) -> io::Result<()> {
    let destination = directory.join(key);
    let staging = directory.join(format!("{key}{PARTIAL_SUFFIX}"));

    fs::create_dir_all(directory)?;
    fs::write(&staging, body)?;
    fs::rename(&staging, &destination)
}

fn missing_is_not_found<T>(result: io::Result<T>) -> io::Result<Option<T>> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

#[derive(Clone, Debug)]
pub(crate) struct DiscordSession {
    pub host: String,
    pub api_prefix: String,
    pub headers: HeaderMap,
}

impl DiscordSession {
    pub fn from_request(head: &RequestHead, headers: &HeaderMap) -> Option<Self> {
        let route = head.api_route()?;
        let api_prefix = head.path.strip_suffix(route)?.to_owned();

        Some(Self {
            host: head.host.clone(),
            api_prefix,
            headers: session_headers(headers),
        })
    }
}

pub(crate) fn session_headers(headers: &HeaderMap) -> HeaderMap {
    let mut kept = HeaderMap::new();

    let dropped = [
        header::CONTENT_TYPE,
        header::CONTENT_LENGTH,
        header::TRANSFER_ENCODING,
        header::CONNECTION,
        header::ACCEPT_ENCODING,
        header::IF_NONE_MATCH,
        header::IF_MODIFIED_SINCE,
        header::IF_MATCH,
        header::IF_UNMODIFIED_SINCE,
        header::IF_RANGE,
    ];

    for (name, value) in headers {
        if !dropped.contains(name) {
            kept.append(name, value.clone());
        }
    }

    kept
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Destination {
    pub host: String,
    pub path_and_query: String,
    pub loopback_port: Option<u16>,
    tls_port: Option<u16>,
}

fn parse_web_url(url: &str) -> Result<Destination, FetchError> {
    let invalid = || FetchError::InvalidUrl {
        url: url.to_owned(),
    };

    let rest = url
        .get(..HTTPS_SCHEME.len())
        .filter(|scheme| scheme.eq_ignore_ascii_case(HTTPS_SCHEME))
        .map(|_| &url[HTTPS_SCHEME.len()..])
        .ok_or_else(invalid)?;
    let host_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());

    let host = rest[..host_end].to_ascii_lowercase();
    let tail = rest[host_end..].split('#').next().unwrap_or_default();

    if host.is_empty() || host.contains(['@', ':']) || ServerName::try_from(host.as_str()).is_err()
    {
        return Err(invalid());
    }

    let path_and_query = match tail {
        "" => "/".to_owned(),
        query if query.starts_with('?') => format!("/{query}"),
        path => path.to_owned(),
    };

    if path_and_query
        .bytes()
        .any(|byte| byte <= b' ' || byte == 0x7f)
    {
        return Err(invalid());
    }

    Ok(Destination {
        host,
        path_and_query,
        loopback_port: None,
        tls_port: None,
    })
}

pub(crate) fn parse_server_url(url: &str) -> Result<Destination, FetchError> {
    let invalid = || FetchError::InvalidUrl {
        url: url.to_owned(),
    };

    let authority_start = url.find("://").ok_or_else(invalid)? + "://".len();
    let authority_end = url[authority_start..]
        .find(['/', '?', '#'])
        .map_or(url.len(), |found| authority_start + found);

    let authority = &url[authority_start..authority_end];

    let Some((name, port)) = authority.rsplit_once(':') else {
        return parse_web_url(url);
    };

    let port: u16 = port.parse().map_err(|_| invalid())?;

    if port == 0 {
        return Err(invalid());
    }

    let bare = format!("{}{name}{}", &url[..authority_start], &url[authority_end..]);
    let destination = parse_web_url(&bare).map_err(|_| invalid())?;

    Ok(Destination {
        host: format!("{}:{port}", destination.host),
        tls_port: Some(port),
        ..destination
    })
}

pub(crate) fn parse_loopback_url(url: &str) -> Result<Destination, FetchError> {
    let invalid = || FetchError::NotLoopback {
        url: url.to_owned(),
    };

    let rest = url
        .get(..HTTP_SCHEME.len())
        .filter(|scheme| scheme.eq_ignore_ascii_case(HTTP_SCHEME))
        .map(|_| &url[HTTP_SCHEME.len()..])
        .ok_or_else(invalid)?;
    let host_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());

    let authority = rest[..host_end].to_ascii_lowercase();
    let tail = rest[host_end..].split('#').next().unwrap_or_default();

    let (name, port) = match authority.rsplit_once(':') {
        Some((name, port)) if !port.contains(']') => (name, port.parse().map_err(|_| invalid())?),
        _ => (authority.as_str(), HTTP_PORT),
    };

    if !LOOPBACK_NAMES.contains(&name) || port == 0 {
        return Err(invalid());
    }

    let path_and_query = match tail {
        "" => "/".to_owned(),
        query if query.starts_with('?') => format!("/{query}"),
        path => path.to_owned(),
    };

    if path_and_query
        .bytes()
        .any(|byte| byte <= b' ' || byte == 0x7f)
    {
        return Err(invalid());
    }

    Ok(Destination {
        host: authority,
        path_and_query,
        loopback_port: Some(port),
        tls_port: None,
    })
}

pub(crate) async fn connect_tls(
    upstream: &Upstream,
    destination: &Destination,
) -> Result<TlsStream<TcpStream>, ProxyError> {
    let host = destination.host.as_str();

    match destination.tls_port {
        Some(port) => {
            let name = host.rsplit_once(':').map_or(host, |(name, _)| name);

            upstream.connect_to(name, port).await
        }

        None => upstream.connect(host).await,
    }
}

pub(crate) fn add_headers(
    headers: &mut HeaderMap,
    added: &[(String, String)],
) -> Result<(), FetchError> {
    for (name, value) in added {
        let header_name = http::HeaderName::from_bytes(name.as_bytes())
            .map_err(|_| FetchError::InvalidHeaderName { name: name.clone() })?;
        let header_value = HeaderValue::from_str(value)
            .map_err(|_| FetchError::InvalidHeaderValue { name: name.clone() })?;

        headers.insert(header_name, header_value);
    }

    Ok(())
}

pub(crate) async fn connect_loopback(port: u16) -> io::Result<TcpStream> {
    match TcpStream::connect((Ipv4Addr::LOCALHOST, port)).await {
        Ok(stream) => Ok(stream),
        Err(_) => TcpStream::connect((Ipv6Addr::LOCALHOST, port)).await,
    }
}

fn redirect_target(location: &str, from: &Destination) -> String {
    let first_delimiter = location.find(['/', '?', '#']).unwrap_or(location.len());
    let has_scheme = location
        .find("://")
        .is_some_and(|scheme| scheme < first_delimiter);

    if has_scheme {
        return location.to_owned();
    }

    if let Some(rest) = location.strip_prefix("//") {
        return format!("{HTTPS_SCHEME}{rest}");
    }

    if location.starts_with('/') {
        return format!("{HTTPS_SCHEME}{}{location}", from.host);
    }

    let path = from.path_and_query.split('?').next().unwrap_or("/");

    if location.starts_with('?') {
        return format!("{HTTPS_SCHEME}{}{path}{location}", from.host);
    }

    let directory = &path[..=path.rfind('/').unwrap_or(0)];

    format!("{HTTPS_SCHEME}{}{directory}{location}", from.host)
}

async fn send<S>(
    host: &str,
    stream: S,
    request: Request<Full<Bytes>>,
) -> Result<Response<Incoming>, FetchError>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let (mut sender, connection) = client_http1::handshake(TokioIo::new(stream))
        .await
        .map_err(|error| {
            debug!(%host, %error, "the HTTP handshake for a plugin request failed");
            FetchError::Connect {
                host: host.to_owned(),
            }
        })?;

    tokio::spawn(connection);

    sender.send_request(request).await.map_err(|error| {
        debug!(%host, %error, "a plugin request failed");
        FetchError::Exchange {
            host: host.to_owned(),
        }
    })
}

struct Answer {
    response: FetchResponse,
    location: Option<String>,
}

fn discord_destination(session: &DiscordSession, route: &str) -> Result<Destination, FetchError> {
    let valid = route.starts_with('/')
        && !route.contains('#')
        && !route.bytes().any(|byte| byte <= b' ' || byte == 0x7f);

    if !valid {
        return Err(FetchError::InvalidRoute {
            route: route.to_owned(),
        });
    }

    Ok(Destination {
        host: session.host.clone(),
        path_and_query: format!("{}{route}", session.api_prefix),
        loopback_port: None,
        tls_port: None,
    })
}

pub(crate) struct Fetcher {
    shared: Arc<Shared>,
    plugin: &'static str,
    discord: Option<DiscordSession>,
    ceiling: Duration,
}

impl Fetcher {
    pub fn new(shared: Arc<Shared>, plugin: &'static str, discord: Option<DiscordSession>) -> Self {
        Self {
            shared,
            plugin,
            discord,
            ceiling: FETCH_TIMEOUT,
        }
    }

    pub fn for_a_command(mut self) -> Self {
        self.ceiling = COMMAND_FETCH_CEILING;
        self
    }

    fn plugin_files(&self, key: &str) -> Result<PathBuf, FetchError> {
        if !is_store_key(key) {
            return Err(FetchError::InvalidStoreKey {
                key: key.to_owned(),
            });
        }

        self.shared
            .plugins
            .file_store()
            .map(|root| root.join(self.plugin))
            .ok_or(FetchError::NoFileStore)
    }

    async fn on_disk<T: Send + 'static>(
        key: &str,
        work: impl FnOnce() -> io::Result<T> + Send + 'static,
    ) -> Result<T, FetchError> {
        let failed = || FetchError::FileStore {
            key: key.to_owned(),
        };

        tokio::task::spawn_blocking(work)
            .await
            .map_err(|_| failed())?
            .map_err(|error| {
                debug!(%key, %error, "a plugin's file could not be used");
                failed()
            })
    }

    async fn stored(
        &self,
        method: &http::Method,
        key: &str,
        raw: Option<&RawBody>,
    ) -> Result<FetchResponse, FetchError> {
        let directory = self.plugin_files(key)?;
        let path = directory.join(key);
        let answer = |status, body| FetchResponse {
            status,
            content_type: None,
            body,
        };

        if *method == http::Method::GET {
            let body = Self::on_disk(key, move || missing_is_not_found(fs::read(path))).await?;

            return Ok(body.map_or_else(|| answer(NOT_FOUND, Vec::new()), |body| answer(OK, body)));
        }

        if *method == http::Method::PUT
            && let Some(raw) = raw
        {
            let owned = key.to_owned();
            let body = raw.data.clone();

            Self::on_disk(key, move || write_file(&directory, &owned, &body)).await?;

            return Ok(answer(NO_CONTENT, Vec::new()));
        }

        if *method == http::Method::DELETE {
            let removed =
                Self::on_disk(key, move || missing_is_not_found(fs::remove_file(path))).await?;

            return Ok(answer(
                if removed.is_some() {
                    NO_CONTENT
                } else {
                    NOT_FOUND
                },
                Vec::new(),
            ));
        }

        Err(FetchError::UnsupportedStore)
    }

    async fn store(
        &self,
        key: &str,
        mut response: FetchResponse,
    ) -> Result<FetchResponse, FetchError> {
        if !response.is_success() {
            return Ok(response);
        }

        let directory = self.plugin_files(key)?;
        let body = std::mem::take(&mut response.body);
        let owned = key.to_owned();

        Self::on_disk(key, move || write_file(&directory, &owned, &body)).await?;

        Ok(response)
    }

    pub async fn run_all(&self, fetches: Vec<Fetch>) -> Vec<Fetched> {
        let results = join_all(fetches.iter().map(|fetch| self.run(fetch))).await;

        fetches
            .into_iter()
            .zip(results)
            .map(|(fetch, result)| Fetched { fetch, result })
            .collect()
    }

    async fn run(&self, fetch: &Fetch) -> Result<FetchResponse, FetchError> {
        let response = match &fetch.target {
            FetchTarget::Stored { key } if fetch.store.is_none() => {
                return self.stored(&fetch.method, key, fetch.raw.as_ref()).await;
            }

            FetchTarget::Discord { .. } | FetchTarget::Stored { .. } if fetch.store.is_some() => {
                return Err(FetchError::UnsupportedStore);
            }

            _ => self.request(fetch).await?,
        };

        match &fetch.store {
            Some(key) => self.store(key, response).await,
            None => Ok(response),
        }
    }

    async fn request(&self, fetch: &Fetch) -> Result<FetchResponse, FetchError> {
        let (destination, mut headers) = match &fetch.target {
            FetchTarget::Discord { route } => {
                let session = self.discord.as_ref().ok_or(FetchError::NoDiscordSession)?;
                let destination = discord_destination(session, route)?;
                let mut headers = session.headers.clone();
                let (path, query) = match destination.path_and_query.split_once('?') {
                    Some((path, query)) => (path.to_owned(), Some(query.to_owned())),
                    None => (destination.path_and_query.clone(), None),
                };

                let head = RequestHead {
                    method: fetch.method.clone(),
                    host: destination.host.clone(),
                    path,
                    query,
                };

                self.shared.plugins.request_headers(&head, &mut headers);

                (destination, headers)
            }

            FetchTarget::Web { url } => {
                let mut headers = HeaderMap::new();

                headers.insert(header::USER_AGENT, HeaderValue::from_static(USER_AGENT));

                (parse_web_url(url)?, headers)
            }

            FetchTarget::Loopback { url } => {
                let mut headers = HeaderMap::new();

                headers.insert(header::USER_AGENT, HeaderValue::from_static(USER_AGENT));

                (parse_loopback_url(url)?, headers)
            }

            FetchTarget::Server { url } => {
                let mut headers = HeaderMap::new();

                headers.insert(header::USER_AGENT, HeaderValue::from_static(USER_AGENT));

                (parse_server_url(url)?, headers)
            }

            FetchTarget::Stored { .. } => return Err(FetchError::UnsupportedStore),
        };

        add_headers(&mut headers, &fetch.headers)?;

        let host = destination.host.clone();
        let follows = matches!(fetch.target, FetchTarget::Web { .. }) && fetch.follow_redirects;

        timeout(
            limit_of(fetch, self.ceiling),
            self.follow(fetch, destination, headers, follows),
        )
        .await
        .unwrap_or(Err(FetchError::TimedOut { host }))
    }

    async fn follow(
        &self,
        fetch: &Fetch,
        mut destination: Destination,
        headers: HeaderMap,
        follows: bool,
    ) -> Result<FetchResponse, FetchError> {
        let mut current = fetch.clone();

        for _ in 0..=MAX_REDIRECTS {
            let host = destination.host.clone();
            let answer = self
                .exchange(&current, destination.clone(), headers.clone())
                .await?;

            let location = answer
                .location
                .filter(|_| follows && REDIRECTS.contains(&answer.response.status));

            let Some(location) = location else {
                return Ok(answer.response);
            };

            if answer.response.status == SEE_OTHER {
                current.method = http::Method::GET;
                current.body = None;
                current.raw = None;
            }

            debug!(%host, %location, "following a redirect for a plugin request");
            destination = parse_web_url(&redirect_target(&location, &destination))?;
        }

        Err(FetchError::TooManyRedirects {
            host: destination.host,
            limit: MAX_REDIRECTS,
        })
    }

    async fn exchange(
        &self,
        fetch: &Fetch,
        destination: Destination,
        mut headers: HeaderMap,
    ) -> Result<Answer, FetchError> {
        let host = destination.host.clone();
        let connect = || FetchError::Connect { host: host.clone() };
        let exchange = || FetchError::Exchange { host: host.clone() };

        let body = match (&fetch.body, &fetch.raw) {
            (Some(body), _) => {
                let body = Bytes::from(body.to_string());

                headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(JSON));
                headers.insert(header::CONTENT_LENGTH, HeaderValue::from(body.len()));
                body
            }

            (None, Some(raw)) => {
                let content_type =
                    HeaderValue::from_str(&raw.content_type).map_err(|_| exchange())?;
                let body = Bytes::from(raw.data.clone());

                headers.insert(header::CONTENT_TYPE, content_type);
                headers.insert(header::CONTENT_LENGTH, HeaderValue::from(body.len()));
                body
            }

            (None, None) => Bytes::new(),
        };

        headers.insert(
            header::HOST,
            HeaderValue::from_str(&host).map_err(|_| connect())?,
        );
        headers.insert(
            header::ACCEPT_ENCODING,
            HeaderValue::from_static("identity"),
        );

        let mut request = Request::builder()
            .method(fetch.method.clone())
            .uri(&destination.path_and_query)
            .body(Full::new(body))
            .map_err(|error| {
                debug!(%host, %error, "building a plugin request failed");
                exchange()
            })?;

        *request.headers_mut() = headers;

        let response = match destination.loopback_port {
            Some(port) => {
                let stream = connect_loopback(port).await.map_err(|error| {
                    debug!(%host, %error, "connecting for a plugin request failed");
                    connect()
                })?;

                send(&host, stream, request).await?
            }

            None => {
                let connected = connect_tls(&self.shared.upstream, &destination).await;
                let stream = connected.map_err(|error| {
                    debug!(%host, %error, "connecting for a plugin request failed");
                    connect()
                })?;

                send(&host, stream, request).await?
            }
        };
        let status = response.status().as_u16();
        let header_text = |name| {
            response
                .headers()
                .get(name)
                .and_then(|value: &HeaderValue| value.to_str().ok())
                .map(str::to_owned)
        };
        let content_type = header_text(header::CONTENT_TYPE);
        let location = header_text(header::LOCATION);

        let body = Limited::new(response.into_body(), FETCH_BODY_LIMIT)
            .collect()
            .await
            .map_err(|error| {
                if error.is::<http_body_util::LengthLimitError>() {
                    FetchError::TooLarge {
                        host: host.clone(),
                        limit: FETCH_BODY_LIMIT,
                    }
                } else {
                    debug!(%host, %error, "reading a plugin response failed");
                    exchange()
                }
            })?
            .to_bytes();

        debug!(%host, status, bytes = body.len(), "plugin request answered");

        Ok(Answer {
            response: FetchResponse {
                status,
                content_type,
                body: body.to_vec(),
            },
            location,
        })
    }
}

#[cfg(test)]
mod tests {
    use http::Method;
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
    };

    use super::*;

    fn destination(host: &str, path_and_query: &str) -> Destination {
        Destination {
            host: host.into(),
            path_and_query: path_and_query.into(),
            loopback_port: None,
            tls_port: None,
        }
    }

    #[tokio::test]
    async fn a_loopback_server_is_reached_over_plain_http() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut request = [0; 1024];

            let read = stream.read(&mut request).await.unwrap();

            stream
                .write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\n\r\nhi")
                .await
                .unwrap();

            String::from_utf8_lossy(&request[..read]).into_owned()
        });

        let stream = connect_loopback(port).await.unwrap();
        let request = Request::post("/v1").body(Full::new(Bytes::new())).unwrap();

        let response = send("localhost", stream, request).await.unwrap();
        let body = response.into_body().collect().await.unwrap().to_bytes();

        assert_eq!(&body[..], b"hi");
        assert!(server.await.unwrap().starts_with("POST /v1 HTTP/1.1"));
    }

    #[test]
    fn loopback_urls_name_only_this_machine() {
        let parsed = parse_loopback_url("http://LocalHost:11434/v1/chat").unwrap();

        assert_eq!(parsed.host, "localhost:11434");
        assert_eq!(parsed.path_and_query, "/v1/chat");
        assert_eq!(parsed.loopback_port, Some(11434));
        assert_eq!(
            parse_loopback_url("http://[::1]").unwrap().loopback_port,
            Some(80)
        );

        for refused in [
            "https://localhost/",
            "http://example.com/",
            "http://localhost.example.com/",
            "http://user@localhost/",
            "http://127.0.0.1:0/",
            "http://localhost:x/",
        ] {
            assert!(parse_loopback_url(refused).is_err(), "{refused}");
        }
    }

    #[test]
    fn only_a_commands_fetch_may_lengthen_its_time_limit() {
        let fetch = Fetch::web(Method::GET, "https://example.org");
        let short = fetch.clone().within(Duration::from_secs(4));
        let long = fetch.clone().within(Duration::from_secs(90));
        let endless = fetch.clone().within(Duration::from_secs(3600));

        for ceiling in [FETCH_TIMEOUT, COMMAND_FETCH_CEILING] {
            assert_eq!(limit_of(&fetch, ceiling), FETCH_TIMEOUT);
            assert_eq!(limit_of(&short, ceiling), Duration::from_secs(4));
        }

        assert_eq!(limit_of(&long, FETCH_TIMEOUT), FETCH_TIMEOUT);
        assert_eq!(
            limit_of(&long, COMMAND_FETCH_CEILING),
            Duration::from_secs(90)
        );
        assert_eq!(
            limit_of(&endless, COMMAND_FETCH_CEILING),
            COMMAND_FETCH_CEILING
        );
    }

    #[test]
    fn store_keys_are_plain_file_names() {
        for key in ["123456789", "a.png", "x_y-z.9"] {
            assert!(is_store_key(key), "{key}");
        }

        for key in [
            "",
            ".hidden",
            "../up",
            "a/b",
            "a b",
            "x.part",
            &"k".repeat(129),
        ] {
            assert!(!is_store_key(key), "{key}");
        }
    }

    #[test]
    fn files_are_written_whole_and_missing_ones_are_not_errors() {
        let directory = std::env::temp_dir().join(format!(
            "vibecord-store-{}-{}",
            std::process::id(),
            unique_suffix()
        ));

        write_file(&directory, "one", b"abc").unwrap();

        assert_eq!(fs::read(directory.join("one")).unwrap(), b"abc");
        assert!(!directory.join("one.part").exists());
        assert_eq!(
            missing_is_not_found(fs::read(directory.join("two"))).unwrap(),
            None
        );

        fs::remove_dir_all(&directory).unwrap();
    }

    fn unique_suffix() -> u128 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    }

    #[test]
    fn redirects_resolve_against_the_page_they_came_from() {
        let from = destination("coverartarchive.org", "/release/abc/sub?x=1");

        assert_eq!(
            redirect_target("https://archive.org/download/x/index.json", &from),
            "https://archive.org/download/x/index.json"
        );
        assert_eq!(
            redirect_target("//ia800.us.archive.org/a.json", &from),
            "https://ia800.us.archive.org/a.json"
        );
        assert_eq!(
            redirect_target("/other", &from),
            "https://coverartarchive.org/other"
        );
        assert_eq!(
            redirect_target("next.json", &from),
            "https://coverartarchive.org/release/abc/next.json"
        );
        assert_eq!(
            redirect_target("http://plain.example/", &from),
            "http://plain.example/"
        );
        assert_eq!(
            redirect_target("next?u=https://x.example", &from),
            "https://coverartarchive.org/release/abc/next?u=https://x.example"
        );
        assert_eq!(
            redirect_target("?page=2", &from),
            "https://coverartarchive.org/release/abc/sub?page=2"
        );
        assert!(parse_web_url(&redirect_target("http://plain.example/", &from)).is_err());
    }

    #[test]
    fn web_urls_must_be_plain_https() {
        assert_eq!(
            parse_web_url("https://Example.com/a/b?c=d#frag"),
            Ok(destination("example.com", "/a/b?c=d"))
        );
        assert_eq!(
            parse_web_url("https://example.com"),
            Ok(destination("example.com", "/"))
        );
        assert_eq!(
            parse_web_url("HTTPS://example.com?q=1"),
            Ok(destination("example.com", "/?q=1"))
        );

        for refused in [
            "http://example.com/",
            "https://",
            "https://user@example.com/",
            "https://example.com:8443/",
            "https://example.com/a b",
            "ftp://example.com/",
            "example.com",
        ] {
            assert_eq!(
                parse_web_url(refused),
                Err(FetchError::InvalidUrl {
                    url: refused.to_owned()
                }),
                "{refused}"
            );
        }
    }

    #[test]
    fn server_urls_may_name_a_port() {
        let parsed = parse_server_url("https://Home.example:32400/plex?a=1").unwrap();

        assert_eq!(parsed.host, "home.example:32400");
        assert_eq!(parsed.path_and_query, "/plex?a=1");
        assert_eq!(parsed.tls_port, Some(32400));
        assert_eq!(
            parse_server_url("https://home.example/a"),
            parse_web_url("https://home.example/a")
        );

        for refused in [
            "http://home.example:8096/",
            "https://home.example:0/",
            "https://home.example:x/",
            "https://user:pass@home.example:8920/",
            "https://:8920/",
            "home.example:8920",
        ] {
            assert!(parse_server_url(refused).is_err(), "{refused}");
        }
    }

    #[test]
    fn discord_routes_join_the_session_api_prefix() {
        let head = RequestHead {
            method: Method::POST,
            host: "discord.com".into(),
            path: "/api/v9/interactions".into(),
            query: None,
        };
        let mut headers = HeaderMap::new();

        headers.insert(header::AUTHORIZATION, HeaderValue::from_static("token"));
        headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(JSON));
        headers.insert(header::CONTENT_LENGTH, HeaderValue::from(12));

        let session = DiscordSession::from_request(&head, &headers).unwrap();

        assert_eq!(session.api_prefix, "/api/v9");
        assert!(session.headers.contains_key(header::AUTHORIZATION));
        assert!(!session.headers.contains_key(header::CONTENT_TYPE));
        assert!(!session.headers.contains_key(header::CONTENT_LENGTH));
        assert_eq!(
            discord_destination(&session, "/users/@me?with=1"),
            Ok(destination("discord.com", "/api/v9/users/@me?with=1"))
        );
        assert_eq!(
            discord_destination(&session, "users/@me"),
            Err(FetchError::InvalidRoute {
                route: "users/@me".into()
            })
        );
    }

    fn shared_with_store(root: PathBuf) -> Arc<Shared> {
        let plugins = crate::PluginHost::new(Vec::new());

        plugins.set_file_store(root);

        Arc::new(Shared {
            authority: crate::CertificateAuthority::ephemeral(Vec::new()).unwrap(),
            upstream: Upstream::public(crate::Resolver::System),
            plugins,
            app: crate::App::new(Box::new(crate::SessionOnlySettings)),
            surface: vibecord_surface::Surface::default(),
            upstream_inflate_failed: std::sync::atomic::AtomicBool::new(false),
            latest_session: parking_lot::Mutex::new(None),
        })
    }

    #[tokio::test]
    async fn stored_put_writes_bytes_for_that_plugin_only() {
        let root = std::env::temp_dir().join(format!(
            "vibecord-store-put-{}-{}",
            std::process::id(),
            unique_suffix()
        ));
        let shared = shared_with_store(root.clone());
        let first = Fetcher::new(Arc::clone(&shared), "message-logger", None);
        let other = Fetcher::new(Arc::clone(&shared), "other-plugin", None);

        let payload = br#"{"version":3,"log":[]}"#.to_vec();
        let written = first
            .run_all(vec![
                Fetch::stored(Method::PUT, "export.json")
                    .bytes("application/json", payload.clone()),
            ])
            .await;

        assert_eq!(
            written[0].result,
            Ok(FetchResponse {
                status: NO_CONTENT,
                content_type: None,
                body: Vec::new(),
            })
        );

        let read_back = first
            .run_all(vec![Fetch::stored(Method::GET, "export.json")])
            .await;
        let from_other = other
            .run_all(vec![Fetch::stored(Method::GET, "export.json")])
            .await;

        assert_eq!(
            read_back[0].result,
            Ok(FetchResponse {
                status: OK,
                content_type: None,
                body: payload,
            })
        );
        assert_eq!(
            from_other[0].result,
            Ok(FetchResponse {
                status: NOT_FOUND,
                content_type: None,
                body: Vec::new(),
            })
        );

        fs::remove_dir_all(&root).unwrap();
    }

    #[tokio::test]
    async fn stored_put_refuses_bad_keys_and_missing_bodies() {
        let root = std::env::temp_dir().join(format!(
            "vibecord-store-bad-{}-{}",
            std::process::id(),
            unique_suffix()
        ));
        let shared = shared_with_store(root.clone());
        let fetcher = Fetcher::new(shared, "message-logger", None);

        let results = fetcher
            .run_all(vec![
                Fetch::stored(Method::PUT, "../escape.json")
                    .bytes("application/json", b"{}".to_vec()),
                Fetch::stored(Method::PUT, "no-body.json"),
                Fetch::stored(Method::PUT, "json-body.json").json(serde_json::json!({})),
            ])
            .await;

        assert_eq!(
            results[0].result,
            Err(FetchError::InvalidStoreKey {
                key: "../escape.json".into(),
            })
        );
        assert_eq!(results[1].result, Err(FetchError::UnsupportedStore));
        assert_eq!(results[2].result, Err(FetchError::UnsupportedStore));
    }
}
