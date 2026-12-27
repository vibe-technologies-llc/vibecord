use std::{
    error::Error,
    io,
    net::IpAddr,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use bytes::Bytes;
use http::{HeaderMap, HeaderName, HeaderValue, Method, Request, Response, Uri, header};
use http_body_util::{BodyExt, Full, Limited};
use hyper::body::Incoming as ResponseBody;
use hyper_util::rt::TokioIo;
use rustls::{ClientConfig, RootCertStore, pki_types::ServerName};
use tokio::{
    fs::File,
    io::{AsyncRead, AsyncWrite, AsyncWriteExt},
    net::TcpStream,
    time::timeout,
};
use tokio_rustls::TlsConnector;

const EXCHANGE_TIMEOUT: Duration = Duration::from_secs(20);
const BODY_LIMIT: usize = 4 * 1024 * 1024;
const USER_AGENT: &str = concat!("vibecord/", env!("CARGO_PKG_VERSION"));
const HTTPS: &str = "https";
const HTTP: &str = "http";

#[derive(Debug, thiserror::Error)]
pub enum HttpError {
    #[error("`{url}` is not an http(s) address with a host")]
    InvalidUrl { url: String },
    #[error("`{url}` is plain http to a host other than this machine; use https")]
    InsecureUrl { url: String },
    #[error("the TLS settings could not be built")]
    TlsConfig(#[source] rustls::Error),
    #[error("`{host}` is not a valid TLS server name")]
    InvalidServerName { host: String },
    #[error("connecting to {host} failed")]
    Connect {
        host: String,
        #[source]
        source: std::io::Error,
    },
    #[error("the TLS handshake with {host} failed")]
    Tls {
        host: String,
        #[source]
        source: std::io::Error,
    },
    #[error("the HTTP handshake with {host} failed")]
    Handshake {
        host: String,
        #[source]
        source: hyper::Error,
    },
    #[error("the header `{name}` has a value that cannot be sent")]
    HeaderValue { name: HeaderName },
    #[error("the request could not be built")]
    Request(#[source] http::Error),
    #[error("sending the request to {host} failed")]
    Send {
        host: String,
        #[source]
        source: hyper::Error,
    },
    #[error("reading the answer from {host} failed")]
    Body {
        host: String,
        #[source]
        source: Box<dyn Error + Send + Sync>,
    },
    #[error("{url} did not answer within {seconds} s")]
    TimedOut { url: String, seconds: u64 },
    #[error("{url} answered with status {status}")]
    Status { url: String, status: u16 },
    #[error("{url} sent more than {limit} bytes")]
    TooLarge { url: String, limit: u64 },
    #[error("writing the download to {path} failed")]
    Write {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Outgoing {
    pub method: Method,
    pub url: String,
    pub headers: Vec<(HeaderName, String)>,
    pub body: Option<(String, Vec<u8>)>,
}

impl Outgoing {
    pub fn new(method: Method, url: impl Into<String>) -> Self {
        Self {
            method,
            url: url.into(),
            headers: Vec::new(),
            body: None,
        }
    }

    pub fn header(mut self, name: HeaderName, value: impl Into<String>) -> Self {
        self.headers.push((name, value.into()));
        self
    }

    pub fn bearer(self, token: &str) -> Self {
        self.header(header::AUTHORIZATION, format!("Bearer {token}"))
    }

    pub fn json(mut self, body: &impl serde::Serialize) -> Self {
        let bytes = serde_json::to_vec(body).unwrap_or_default();

        self.body = Some(("application/json".to_owned(), bytes));
        self
    }

    pub fn form(mut self, pairs: &[(&str, &str)]) -> Self {
        let encoded = pairs
            .iter()
            .map(|(name, value)| format!("{}={}", form_encode(name), form_encode(value)))
            .collect::<Vec<_>>()
            .join("&");

        self.body = Some((
            "application/x-www-form-urlencoded".to_owned(),
            encoded.into_bytes(),
        ));
        self
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Incoming {
    pub status: u16,
    pub headers: HeaderMap,
    pub body: Vec<u8>,
}

impl Incoming {
    pub fn number(&self, header: &str) -> Option<u64> {
        self.headers.get(header)?.to_str().ok()?.parse().ok()
    }

    pub fn is_success(&self) -> bool {
        (200..300).contains(&self.status)
    }

    pub fn json<T: serde::de::DeserializeOwned>(&self) -> Option<T> {
        serde_json::from_slice(&self.body).ok()
    }
}

pub fn form_encode(text: &str) -> String {
    let mut encoded = String::with_capacity(text.len());

    for byte in text.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                encoded.push(char::from(byte));
            }

            _ => encoded.push_str(&format!("%{byte:02X}")),
        }
    }

    encoded
}

pub fn is_loopback_host(host: &str) -> bool {
    let bare = host.trim_start_matches('[').trim_end_matches(']');

    bare.eq_ignore_ascii_case("localhost")
        || bare.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

#[derive(Clone)]
pub struct HttpsClient {
    connector: TlsConnector,
}

impl HttpsClient {
    pub fn new() -> Result<Self, HttpError> {
        let roots = RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        let mut config =
            ClientConfig::builder_with_provider(Arc::new(rustls_graviola::default_provider()))
                .with_safe_default_protocol_versions()
                .map_err(HttpError::TlsConfig)?
                .with_root_certificates(roots)
                .with_no_client_auth();

        config.alpn_protocols = vec![b"http/1.1".to_vec()];

        Ok(Self {
            connector: TlsConnector::from(Arc::new(config)),
        })
    }

    pub async fn send(&self, outgoing: Outgoing) -> Result<Incoming, HttpError> {
        let url = outgoing.url.clone();

        timeout(EXCHANGE_TIMEOUT, self.exchange(outgoing))
            .await
            .map_err(|_| HttpError::TimedOut {
                url,
                seconds: EXCHANGE_TIMEOUT.as_secs(),
            })?
    }

    pub async fn download(
        &self,
        outgoing: Outgoing,
        path: &Path,
        limit: u64,
        progress: &(dyn Fn(u64, Option<u64>) + Send + Sync),
    ) -> Result<(), HttpError> {
        let url = outgoing.url.clone();
        let timed_out = |_| HttpError::TimedOut {
            url: url.clone(),
            seconds: EXCHANGE_TIMEOUT.as_secs(),
        };
        let write_failed = |source| HttpError::Write {
            path: path.to_owned(),
            source,
        };

        let (host, response) = timeout(EXCHANGE_TIMEOUT, self.respond(outgoing))
            .await
            .map_err(timed_out)??;

        if !response.status().is_success() {
            return Err(HttpError::Status {
                url: url.clone(),
                status: response.status().as_u16(),
            });
        }

        let total = response
            .headers()
            .get(header::CONTENT_LENGTH)
            .and_then(|length| length.to_str().ok()?.parse().ok());
        let mut body = response.into_body();
        let mut file = File::create(path).await.map_err(write_failed)?;
        let mut received = 0;

        while let Some(frame) = timeout(EXCHANGE_TIMEOUT, body.frame())
            .await
            .map_err(timed_out)?
        {
            let frame = frame.map_err(|source| HttpError::Body {
                host: host.clone(),
                source: source.into(),
            })?;
            let Some(chunk) = frame.data_ref() else {
                continue;
            };

            received += chunk.len() as u64;

            if received > limit {
                return Err(HttpError::TooLarge {
                    url: url.clone(),
                    limit,
                });
            }

            file.write_all(chunk).await.map_err(write_failed)?;
            progress(received, total);
        }

        file.flush().await.map_err(write_failed)
    }

    async fn exchange(&self, outgoing: Outgoing) -> Result<Incoming, HttpError> {
        let (host, response) = self.respond(outgoing).await?;
        let status = response.status().as_u16();
        let headers = response.headers().clone();

        let body = Limited::new(response.into_body(), BODY_LIMIT)
            .collect()
            .await
            .map_err(|source| HttpError::Body { host, source })?
            .to_bytes()
            .to_vec();

        Ok(Incoming {
            status,
            headers,
            body,
        })
    }

    async fn respond(
        &self,
        outgoing: Outgoing,
    ) -> Result<(String, Response<ResponseBody>), HttpError> {
        let invalid = || HttpError::InvalidUrl {
            url: outgoing.url.clone(),
        };
        let uri: Uri = outgoing.url.parse().map_err(|_| invalid())?;

        let host = uri.host().ok_or_else(invalid)?.to_owned();
        let secure = match uri.scheme_str() {
            Some(HTTPS) => true,
            Some(HTTP) if is_loopback_host(&host) => false,

            Some(HTTP) => {
                return Err(HttpError::InsecureUrl {
                    url: outgoing.url.clone(),
                });
            }

            _ => return Err(invalid()),
        };
        let port = uri.port_u16().unwrap_or(if secure { 443 } else { 80 });
        let bare = host
            .trim_start_matches('[')
            .trim_end_matches(']')
            .to_owned();

        let tcp = TcpStream::connect((bare.as_str(), port))
            .await
            .map_err(|source| HttpError::Connect {
                host: host.clone(),
                source,
            })?;

        if !secure {
            let response = respond_over(tcp, &uri, &host, outgoing).await?;

            return Ok((host, response));
        }

        let name = ServerName::try_from(bare.clone())
            .map_err(|_| HttpError::InvalidServerName { host: host.clone() })?;
        let tls = self
            .connector
            .connect(name, tcp)
            .await
            .map_err(|source| HttpError::Tls {
                host: host.clone(),
                source,
            })?;

        let response = respond_over(tls, &uri, &host, outgoing).await?;

        Ok((host, response))
    }
}

async fn respond_over<S>(
    stream: S,
    uri: &Uri,
    host: &str,
    outgoing: Outgoing,
) -> Result<Response<ResponseBody>, HttpError>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
        .await
        .map_err(|source| HttpError::Handshake {
            host: host.to_owned(),
            source,
        })?;

    tokio::spawn(connection);

    let authority = uri
        .authority()
        .map_or_else(|| host.to_owned(), ToString::to_string);
    let target = uri
        .path_and_query()
        .map_or_else(|| "/".to_owned(), ToString::to_string);

    let mut builder = Request::builder()
        .method(outgoing.method)
        .uri(target)
        .header(header::HOST, authority)
        .header(header::USER_AGENT, USER_AGENT)
        .header(header::ACCEPT_ENCODING, "identity");

    for (name, value) in outgoing.headers {
        let value = HeaderValue::from_str(&value)
            .map_err(|_| HttpError::HeaderValue { name: name.clone() })?;

        builder = builder.header(name, value);
    }

    let body = match outgoing.body {
        Some((content_type, bytes)) => {
            builder = builder.header(header::CONTENT_TYPE, content_type);
            Bytes::from(bytes)
        }

        None => Bytes::new(),
    };
    let request = builder.body(Full::new(body)).map_err(HttpError::Request)?;

    sender
        .send_request(request)
        .await
        .map_err(|source| HttpError::Send {
            host: host.to_owned(),
            source,
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_this_machine_may_be_reached_without_tls() {
        assert!(is_loopback_host("127.0.0.1"));
        assert!(is_loopback_host("[::1]"));
        assert!(is_loopback_host("LocalHost"));
        assert!(!is_loopback_host("sync.example.org"));
        assert!(!is_loopback_host("10.0.0.1"));
    }

    #[tokio::test]
    async fn plain_http_elsewhere_is_refused_before_connecting() {
        let client = HttpsClient::new().unwrap();

        let refused = client
            .send(Outgoing::new(
                Method::GET,
                "http://sync.example.org/v1/settings",
            ))
            .await;

        assert!(matches!(refused, Err(HttpError::InsecureUrl { .. })));
    }

    #[test]
    fn forms_encode_everything_but_the_unreserved() {
        assert_eq!(form_encode("a b&c=d/é"), "a%20b%26c%3Dd%2F%C3%A9");
    }
}
