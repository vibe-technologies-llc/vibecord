use std::{io, net::SocketAddr};

use crate::AuthorityError;

#[derive(Debug, thiserror::Error)]
pub enum ProxyError {
    #[error("binding the proxy listener on {address} failed")]
    Bind {
        address: SocketAddr,
        #[source]
        source: io::Error,
    },
    #[error("reading the proxy listener address failed")]
    LocalAddress(#[source] io::Error),
    #[error("accepting a client connection failed")]
    Accept(#[source] io::Error),
    #[error("TLS handshake with the client failed")]
    ClientHandshake(#[source] io::Error),
    #[error("the client did not name a server in its TLS handshake")]
    MissingServerName,
    #[error("the TLS server name differs from the CONNECT destination")]
    MismatchedServerName,
    #[error("issuing a certificate failed")]
    Authority(#[from] AuthorityError),
    #[error("resolving {host} failed")]
    Resolve {
        host: String,
        #[source]
        source: io::Error,
    },
    #[error("{host} resolved to no addresses")]
    NoAddress { host: String },
    #[error("connecting to {host} failed")]
    UpstreamConnect {
        host: String,
        #[source]
        source: io::Error,
    },
    #[error("`{host}` is not a valid TLS server name")]
    InvalidServerName { host: String },
    #[error("HTTP exchange failed")]
    Http(#[from] hyper::Error),
    #[error("reading the request body failed")]
    RequestBody(#[source] Box<dyn std::error::Error + Send + Sync>),
    #[error("reading the response body failed")]
    ResponseBody(#[source] hyper::Error),
    #[error("rewriting the gateway URI failed")]
    GatewayUri(#[from] ::http::Error),
    #[error("websocket transport failed")]
    WebSocket(#[from] tokio_tungstenite::tungstenite::Error),
    #[error("compressing a gateway payload failed")]
    Compress(#[from] flate2::CompressError),
    #[error("inflating the upstream gateway stream failed")]
    Inflate(#[from] flate2::DecompressError),
    #[error("the upstream gateway stream stopped inflating before its sync flush")]
    InflateStalled,
    #[error("an inflated gateway payload is not UTF-8")]
    GatewayPayloadNotUtf8(#[source] std::string::FromUtf8Error),
    #[error("relaying a passthrough connection failed")]
    Relay(#[source] io::Error),
}
