use std::sync::{Arc, atomic::Ordering};

use futures_util::{SinkExt, StreamExt};
use serde_json::json;
use tokio::{
    io::{AsyncRead, AsyncWrite},
    sync::broadcast::{Receiver, error::RecvError},
};
use tokio_tungstenite::{
    WebSocketStream,
    tungstenite::{Message, protocol::Role},
};
use tracing::{debug, warn};
use vibecord_plugin_api::{Dispatch, Opcode};
use vibecord_surface::{Surface, TransportCompression};

use crate::{GatewayEncoder, Inbound, Outbound, ProxyError, Shared, ZlibInflater};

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
        inflate_upstream: bool,
        upstream_query: String,
    },
    Passthrough(PassthroughReason),
}

impl GatewayPlan {
    pub fn for_request(
        surface: &Surface,
        host: &str,
        query: Option<&str>,
        compress_upstream: bool,
    ) -> Self {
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

        let inflate_upstream = compress_upstream
            && surface.compression(&names.upstream_compression)
                == Some(TransportCompression::ZlibStream);

        let mut upstream_pairs: Vec<String> = pairs
            .iter()
            .filter(|(name, _)| *name != names.compress_param)
            .map(|(name, value)| {
                if value.is_empty() {
                    (*name).to_owned()
                } else {
                    format!("{name}={value}")
                }
            })
            .collect();

        if inflate_upstream {
            upstream_pairs.push(format!(
                "{}={}",
                names.compress_param, names.upstream_compression
            ));
        }

        Self::Bridge {
            compression,
            inflate_upstream,
            upstream_query: upstream_pairs.join("&"),
        }
    }
}

async fn forward_inbound<D>(
    client: &mut WebSocketStream<D>,
    encoder: &mut GatewayEncoder,
    shared: &Shared,
    text: String,
) -> Result<(), ProxyError>
where
    D: AsyncRead + AsyncWrite + Unpin,
{
    match shared.plugins.inbound(&text) {
        Inbound::Unchanged => client.send(encoder.encode(text)?).await?,
        Inbound::Rewritten(frames) => {
            for frame in frames {
                client.feed(encoder.encode(frame)?).await?;
            }
            client.flush().await?;
        }
    }

    Ok(())
}

async fn inject<D>(
    client: &mut WebSocketStream<D>,
    encoder: &mut GatewayEncoder,
    shared: &Shared,
    events: Vec<Dispatch>,
) -> Result<(), ProxyError>
where
    D: AsyncRead + AsyncWrite + Unpin,
{
    let seq = shared.plugins.last_sequence();

    for event in events {
        let frame = json!({ "op": Opcode::DISPATCH.0, "t": event.name, "s": seq, "d": event.data });

        client.feed(encoder.encode(frame.to_string())?).await?;
    }

    client.flush().await?;

    Ok(())
}

async fn next_injection(feed: &mut Receiver<Vec<Dispatch>>) -> Option<Vec<Dispatch>> {
    loop {
        match feed.recv().await {
            Ok(events) => return Some(events),
            Err(RecvError::Lagged(skipped)) => {
                warn!(
                    skipped,
                    "dropped vibecord replies the client was too slow to take"
                );
            }
            Err(RecvError::Closed) => return None,
        }
    }
}

pub async fn bridge<D, U>(
    downstream: D,
    upstream: U,
    compression: Option<TransportCompression>,
    inflate_upstream: bool,
    shared: Arc<Shared>,
) -> Result<(), ProxyError>
where
    D: AsyncRead + AsyncWrite + Unpin,
    U: AsyncRead + AsyncWrite + Unpin,
{
    let mut client = WebSocketStream::from_raw_socket(downstream, Role::Server, None).await;
    let mut server = WebSocketStream::from_raw_socket(upstream, Role::Client, None).await;
    let mut encoder = GatewayEncoder::new(compression);
    let mut inflater = inflate_upstream.then(ZlibInflater::default);
    let mut wire_bytes = 0_usize;
    let mut payload_bytes = 0_usize;
    let mut feed = shared.app.subscribe();

    loop {
        tokio::select! {
            Some(events) = next_injection(&mut feed) => {
                inject(&mut client, &mut encoder, &shared, events).await?;
            },
            frame = server.next() => match frame {
                None => break,
                Some(frame) => match frame? {
                    Message::Text(text) => {
                        wire_bytes += text.len();
                        payload_bytes += text.len();
                        forward_inbound(&mut client, &mut encoder, &shared, text.as_str().to_owned()).await?;
                    }
                    Message::Binary(bytes) => {
                        wire_bytes += bytes.len();

                        let Some(inflater) = inflater.as_mut() else {
                            warn!(length = bytes.len(), "gateway sent a binary frame on an uncompressed bridge; forwarding untouched");
                            client.send(Message::Binary(bytes)).await?;
                            continue;
                        };

                        match inflater.push(&bytes) {
                            Ok(None) => {}
                            Ok(Some(text)) => {
                                payload_bytes += text.len();
                                forward_inbound(&mut client, &mut encoder, &shared, text).await?;
                            }
                            Err(error) => {
                                warn!(%error, "inflating the upstream gateway failed; closing so the client reconnects uncompressed");
                                shared.upstream_inflate_failed.store(true, Ordering::Relaxed);
                                break;
                            }
                        }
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

    debug!(wire_bytes, payload_bytes, "gateway bridge closed");

    let _ = client.close(None).await;
    let _ = server.close(None).await;

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan(host: &str, query: &str) -> GatewayPlan {
        GatewayPlan::for_request(&Surface::default(), host, Some(query), true)
    }

    #[test]
    fn json_gateway_is_bridged_with_zlib_upstream() {
        assert_eq!(
            plan(
                "gateway.discord.gg",
                "encoding=json&v=9&compress=zstd-stream"
            ),
            GatewayPlan::Bridge {
                compression: Some(TransportCompression::ZstdStream),
                inflate_upstream: true,
                upstream_query: "encoding=json&v=9&compress=zlib-stream".into(),
            }
        );
        assert_eq!(
            plan("gateway-us-east1-b.discord.gg", "v=9&encoding=json"),
            GatewayPlan::Bridge {
                compression: None,
                inflate_upstream: true,
                upstream_query: "v=9&encoding=json&compress=zlib-stream".into(),
            }
        );
    }

    #[test]
    fn upstream_stays_plain_after_a_failure_or_when_unset() {
        let surface = Surface::default();
        let mut unset = Surface::default();

        unset.gateway_query.upstream_compression = String::new();

        for (surface, compress_upstream) in [(&surface, false), (&unset, true)] {
            assert_eq!(
                GatewayPlan::for_request(
                    surface,
                    "gateway.discord.gg",
                    Some("encoding=json&v=9&compress=zstd-stream"),
                    compress_upstream
                ),
                GatewayPlan::Bridge {
                    compression: Some(TransportCompression::ZstdStream),
                    inflate_upstream: false,
                    upstream_query: "encoding=json&v=9".into(),
                }
            );
        }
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
