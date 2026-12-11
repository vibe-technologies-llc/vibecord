use std::{sync::Arc, time::Duration};

use bytes::Bytes;
use futures_util::future::join_all;
use http::{HeaderMap, HeaderValue, Request, header};
use http_body_util::{BodyExt, Full, Limited};
use hyper::client::conn::http1 as client_http1;
use hyper_util::rt::TokioIo;
use rustls::pki_types::ServerName;
use tokio::time::timeout;
use tracing::debug;
use vibecord_plugin_api::{Fetch, FetchError, FetchResponse, FetchTarget, Fetched, RequestHead};

use crate::Shared;

pub(crate) const MAX_FETCHES_PER_ROUND: usize = 8;
const FETCH_TIMEOUT: Duration = Duration::from_secs(20);
const FETCH_BODY_LIMIT: usize = 8 * 1024 * 1024;
const USER_AGENT: &str = concat!("vibecord/", env!("CARGO_PKG_VERSION"));
const JSON: &str = "application/json";
const HTTPS_SCHEME: &str = "https://";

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

#[derive(Debug, PartialEq, Eq)]
struct Destination {
    host: String,
    path_and_query: String,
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
    })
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
    })
}

pub(crate) struct Fetcher {
    shared: Arc<Shared>,
    discord: Option<DiscordSession>,
}

impl Fetcher {
    pub fn new(shared: Arc<Shared>, discord: Option<DiscordSession>) -> Self {
        Self { shared, discord }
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
        let (destination, headers) = match &fetch.target {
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
        };

        let host = destination.host.clone();

        timeout(FETCH_TIMEOUT, self.exchange(fetch, destination, headers))
            .await
            .unwrap_or(Err(FetchError::TimedOut { host }))
    }

    async fn exchange(
        &self,
        fetch: &Fetch,
        destination: Destination,
        mut headers: HeaderMap,
    ) -> Result<FetchResponse, FetchError> {
        let host = destination.host;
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

        let tls = self.shared.upstream.connect(&host).await.map_err(|error| {
            debug!(%host, %error, "connecting for a plugin request failed");
            connect()
        })?;
        let (mut sender, connection) =
            client_http1::handshake(TokioIo::new(tls))
                .await
                .map_err(|error| {
                    debug!(%host, %error, "the HTTP handshake for a plugin request failed");
                    connect()
                })?;

        tokio::spawn(connection);

        let response = sender.send_request(request).await.map_err(|error| {
            debug!(%host, %error, "a plugin request failed");
            exchange()
        })?;
        let status = response.status().as_u16();
        let content_type = response
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned);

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

        Ok(FetchResponse {
            status,
            content_type,
            body: body.to_vec(),
        })
    }
}

#[cfg(test)]
mod tests {
    use http::Method;

    use super::*;

    fn destination(host: &str, path_and_query: &str) -> Destination {
        Destination {
            host: host.into(),
            path_and_query: path_and_query.into(),
        }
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
}
