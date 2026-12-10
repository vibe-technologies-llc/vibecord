use std::sync::Arc;

use futures_util::{SinkExt, StreamExt};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio_tungstenite::{
    WebSocketStream,
    tungstenite::{Message, protocol::Role},
};
use tracing::{debug, warn};
use vibecord_surface::{Surface, TransportCompression};

use crate::{GatewayEncoder, Inbound, Outbound, ProxyError, Shared};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PassthroughReason {
    NotGateway,
    UnsupportedEncoding(String),
    UnknownCompression(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GatewayPlan {
    Bridge {
        compression: Option<TransportCompression>,
        upstream_query: String,
    },
    Passthrough(PassthroughReason),
}

impl GatewayPlan {
    pub fn for_request(surface: &Surface, host: &str, query: Option<&str>) -> Self {
        if !surface.is_gateway(host) {
            return Self::Passthrough(PassthroughReason::NotGateway);
        }

        let names = &surface.gateway_query;
        let pairs: Vec<(&str, &str)> = query
            .unwrap_or_default()
            .split('&')
            .filter(|pair| !pair.is_empty())
            .map(|pair| pair.split_once('=').unwrap_or((pair, "")))
            .collect();

        let lookup = |key: &str| {
            pairs
                .iter()
                .find(|(name, _)| *name == key)
                .map(|(_, value)| *value)
        };

        let encoding = lookup(&names.encoding_param).unwrap_or(&names.default_encoding);

        if encoding != names.bridged_encoding {
            return Self::Passthrough(PassthroughReason::UnsupportedEncoding(encoding.to_owned()));
        }

        let compression = match lookup(&names.compress_param) {
            None => None,
            Some(name) => match surface.compression(name) {
                Some(compression) => Some(compression),
                None => {
                    return Self::Passthrough(PassthroughReason::UnknownCompression(
                        name.to_owned(),
                    ));
                }
            },
        };

        let upstream_query = pairs
            .iter()
            .filter(|(name, _)| *name != names.compress_param)
            .map(|(name, value)| {
                if value.is_empty() {
                    (*name).to_owned()
                } else {
                    format!("{name}={value}")
                }
            })
            .collect::<Vec<_>>()
            .join("&");

        Self::Bridge {
            compression,
            upstream_query,
        }
    }
}

pub async fn bridge<D, U>(
    downstream: D,
    upstream: U,
    compression: Option<TransportCompression>,
    shared: Arc<Shared>,
) -> Result<(), ProxyError>
where
    D: AsyncRead + AsyncWrite + Unpin,
    U: AsyncRead + AsyncWrite + Unpin,
{
    let mut client = WebSocketStream::from_raw_socket(downstream, Role::Server, None).await;
    let mut server = WebSocketStream::from_raw_socket(upstream, Role::Client, None).await;
    let mut encoder = GatewayEncoder::new(compression);

    loop {
        tokio::select! {
            frame = server.next() => match frame {
                None => break,
                Some(frame) => match frame? {
                    Message::Text(text) => match shared.plugins.inbound(text.as_str()) {
                        Inbound::Unchanged => client.send(encoder.encode(text.as_str().to_owned())?).await?,
                        Inbound::Rewritten(frames) => {
                            for frame in frames {
                                client.feed(encoder.encode(frame)?).await?;
                            }
                            client.flush().await?;
                        }
                    },
                    Message::Binary(bytes) => {
                        warn!(length = bytes.len(), "gateway sent a binary frame on an uncompressed bridge; forwarding untouched");
                        client.send(Message::Binary(bytes)).await?;
                    }
                    Message::Close(close) => {
                        debug!(?close, "gateway closed the connection");
                        let _ = client.send(Message::Close(close)).await;
                        break;
                    }
                    Message::Ping(_) | Message::Pong(_) | Message::Frame(_) => {}
                },
            },
            frame = client.next() => match frame {
                None => break,
                Some(frame) => match frame? {
                    Message::Text(text) => match shared.plugins.outbound(text.as_str()) {
                        Outbound::Unchanged => server.send(Message::Text(text)).await?,
                        Outbound::Rewritten(text) => server.send(Message::text(text)).await?,
                        Outbound::Drop => {}
                    },
                    Message::Binary(bytes) => server.send(Message::Binary(bytes)).await?,
                    Message::Close(close) => {
                        debug!(?close, "client closed the gateway connection");
                        let _ = server.send(Message::Close(close)).await;
                        break;
                    }
                    Message::Ping(_) | Message::Pong(_) | Message::Frame(_) => {}
                },
            },
        }
    }

    let _ = client.close(None).await;
    let _ = server.close(None).await;

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan(host: &str, query: &str) -> GatewayPlan {
        GatewayPlan::for_request(&Surface::default(), host, Some(query))
    }

    #[test]
    fn json_gateway_is_bridged_without_upstream_compression() {
        assert_eq!(
            plan(
                "gateway.discord.gg",
                "encoding=json&v=9&compress=zstd-stream"
            ),
            GatewayPlan::Bridge {
                compression: Some(TransportCompression::ZstdStream),
                upstream_query: "encoding=json&v=9".into(),
            }
        );
        assert_eq!(
            plan("gateway-us-east1-b.discord.gg", "v=9&encoding=json"),
            GatewayPlan::Bridge {
                compression: None,
                upstream_query: "v=9&encoding=json".into(),
            }
        );
    }

    #[test]
    fn unknown_shapes_fall_back_to_passthrough() {
        assert_eq!(
            plan("gateway.discord.gg", "encoding=etf&v=9"),
            GatewayPlan::Passthrough(PassthroughReason::UnsupportedEncoding("etf".into()))
        );
        assert_eq!(
            plan("gateway.discord.gg", "encoding=json&compress=brotli-stream"),
            GatewayPlan::Passthrough(PassthroughReason::UnknownCompression(
                "brotli-stream".into()
            ))
        );
        assert_eq!(
            plan("remote-auth-gateway.discord.gg", "v=2"),
            GatewayPlan::Passthrough(PassthroughReason::NotGateway)
        );
    }
}
