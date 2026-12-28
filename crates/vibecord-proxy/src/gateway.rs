use std::sync::{Arc, atomic::Ordering};

use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    sync::broadcast::{Receiver, error::RecvError},
};
use tokio_tungstenite::{
    WebSocketStream,
    tungstenite::{Message, protocol::Role},
};
use tracing::{debug, warn};
use vibecord_plugin_api::{Dispatch, GatewayCommand, Opcode};
use vibecord_surface::{Surface, TransportCompression};

use crate::{
    EtfKeys, GatewayEncoder, Inbound, Outbound, ProxyError, Shared, ZlibInflater, decode_etf,
    encode_etf,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PassthroughReason {
    NotGateway,
    UnsupportedEncoding(String),
    UnknownCompression(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GatewayEncoding {
    Json,
    Etf,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GatewayPlan {
    Bridge {
        encoding: GatewayEncoding,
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

        let encoding = if encoding == names.bridged_encoding {
            GatewayEncoding::Json
        } else if encoding == names.etf_encoding {
            GatewayEncoding::Etf
        } else {
            return Self::Passthrough(PassthroughReason::UnsupportedEncoding(encoding.to_owned()));
        };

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
            encoding,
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

async fn forward_inbound_etf<D>(
    client: &mut WebSocketStream<D>,
    encoder: &mut GatewayEncoder,
    shared: &Shared,
    payload: Vec<u8>,
    keys: &mut EtfKeys,
) -> Result<(), ProxyError>
where
    D: AsyncRead + AsyncWrite + Unpin,
{
    let (value, style) = match decode_etf(&payload) {
        Ok(decoded) => decoded,

        Err(error) => {
            debug!(%error, "an ETF gateway payload could not be read; forwarding it without plugins");
            return Ok(client.send(encoder.encode_binary(&payload)?).await?);
        }
    };

    *keys = style;

    match shared.plugins.inbound(&value.to_string()) {
        Inbound::Unchanged => client.send(encoder.encode_binary(&payload)?).await?,

        Inbound::Rewritten(frames) => {
            for frame in frames.iter().filter_map(|frame| json_frame(frame)) {
                client
                    .feed(encoder.encode_binary(&encode_etf(&frame, style))?)
                    .await?;
            }

            client.flush().await?;
        }
    }

    Ok(())
}

fn json_frame(text: &str) -> Option<Value> {
    serde_json::from_str(text)
        .inspect_err(|error| warn!(%error, "a rewritten gateway frame is not JSON; dropping it"))
        .ok()
}

fn outbound_etf(shared: &Shared, payload: &[u8]) -> Option<Message> {
    let Ok((value, style)) = decode_etf(payload) else {
        return Some(Message::binary(payload.to_vec()));
    };

    match shared.plugins.outbound(&value.to_string()) {
        Outbound::Unchanged => Some(Message::binary(payload.to_vec())),
        Outbound::Rewritten(text) => json_frame(&text)
            .map(|frame| Message::binary(encode_etf(&frame, style)))
            .or_else(|| Some(Message::binary(payload.to_vec()))),
        Outbound::Drop => None,
    }
}

async fn inject<D>(
    client: &mut WebSocketStream<D>,
    encoder: &mut GatewayEncoder,
    shared: &Shared,
    events: Vec<Dispatch>,
    etf_keys: Option<EtfKeys>,
) -> Result<(), ProxyError>
where
    D: AsyncRead + AsyncWrite + Unpin,
{
    let seq = shared.plugins.last_sequence();

    for event in events {
        let frame = json!({ "op": Opcode::DISPATCH.0, "t": event.name, "s": seq, "d": event.data });

        let message = match etf_keys {
            Some(keys) => encoder.encode_binary(&encode_etf(&frame, keys))?,
            None => encoder.encode(frame.to_string())?,
        };

        client.feed(message).await?;
    }

    client.flush().await?;

    Ok(())
}

async fn next_from<T: Clone>(feed: &mut Receiver<T>) -> Option<T> {
    loop {
        match feed.recv().await {
            Ok(item) => return Some(item),

            Err(RecvError::Lagged(skipped)) => {
                warn!(
                    skipped,
                    "dropped vibecord replies or plugin commands the bridge was too slow to take"
                );
            }

            Err(RecvError::Closed) => return None,
        }
    }
}

fn opens_session(op: Option<u64>) -> bool {
    op.is_some_and(|op| op == u64::from(Opcode::IDENTIFY.0) || op == u64::from(Opcode::RESUME.0))
}

fn op_of(frame: &Value) -> Option<u64> {
    frame.get("op").and_then(Value::as_u64)
}

fn client_opens_session(message: &Message, encoding: GatewayEncoding) -> bool {
    match (message, encoding) {
        (Message::Text(text), _) => {
            opens_session(json_frame(text.as_str()).as_ref().and_then(op_of))
        }

        (Message::Binary(bytes), GatewayEncoding::Etf) => {
            opens_session(decode_etf(bytes).ok().and_then(|(frame, _)| op_of(&frame)))
        }

        _ => false,
    }
}

async fn forward_outbound<U>(
    server: &mut WebSocketStream<U>,
    shared: &Shared,
    message: Message,
    encoding: GatewayEncoding,
) -> Result<(), ProxyError>
where
    U: AsyncRead + AsyncWrite + Unpin,
{
    match message {
        Message::Text(text) => match shared.plugins.outbound(text.as_str()) {
            Outbound::Unchanged => server.send(Message::Text(text)).await?,
            Outbound::Rewritten(text) => server.send(Message::text(text)).await?,
            Outbound::Drop => {}
        },

        Message::Binary(bytes) if encoding == GatewayEncoding::Etf => {
            if let Some(message) = outbound_etf(shared, &bytes) {
                server.send(message).await?;
            }
        }

        other => server.send(other).await?,
    }

    Ok(())
}

async fn send_command<U>(
    server: &mut WebSocketStream<U>,
    shared: &Shared,
    command: GatewayCommand,
    encoding: GatewayEncoding,
    etf_keys: EtfKeys,
) -> Result<(), ProxyError>
where
    U: AsyncRead + AsyncWrite + Unpin,
{
    let text = json!({ "op": command.op.0, "d": command.data }).to_string();
    let text = match shared.plugins.outbound_from_plugin(&text) {
        Outbound::Unchanged => text,
        Outbound::Rewritten(rewritten) => rewritten,
        Outbound::Drop => return Ok(()),
    };

    let message = match encoding {
        GatewayEncoding::Json => Message::text(text),
        GatewayEncoding::Etf => match json_frame(&text) {
            Some(frame) => Message::binary(encode_etf(&frame, etf_keys)),
            None => return Ok(()),
        },
    };

    server.send(message).await?;

    Ok(())
}

pub async fn bridge<D, U>(
    downstream: D,
    upstream: U,
    encoding: GatewayEncoding,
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
    let mut commands = shared.app.subscribe_upstream();
    let mut identified = false;
    let mut etf_keys = EtfKeys::Atom;

    loop {
        tokio::select! {
            Some(command) = next_from(&mut commands), if identified => {
                send_command(&mut server, &shared, command, encoding, etf_keys).await?;
            },
            Some(events) = next_from(&mut feed) => {
                let keys = (encoding == GatewayEncoding::Etf).then_some(etf_keys);

                inject(&mut client, &mut encoder, &shared, events, keys).await?;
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

                        let inflated = match (inflater.as_mut(), encoding) {
                            (Some(inflater), _) => inflater.push_bytes(&bytes),
                            (None, GatewayEncoding::Etf) => Ok(Some(bytes.to_vec())),
                            (None, GatewayEncoding::Json) => {
                                warn!(length = bytes.len(), "gateway sent a binary frame on an uncompressed bridge; forwarding untouched");
                                client.send(Message::Binary(bytes)).await?;
                                continue;
                            }
                        };

                        let payload = match inflated {
                            Ok(None) => continue,
                            Ok(Some(payload)) => payload,
                            Err(error) => {
                                warn!(%error, "inflating the upstream gateway failed; closing so the client reconnects uncompressed");
                                shared.upstream_inflate_failed.store(true, Ordering::Relaxed);
                                break;
                            }
                        };

                        payload_bytes += payload.len();

                        match encoding {
                            GatewayEncoding::Etf => {
                                forward_inbound_etf(&mut client, &mut encoder, &shared, payload, &mut etf_keys).await?;
                            }
                            GatewayEncoding::Json => match String::from_utf8(payload) {
                                Ok(text) => forward_inbound(&mut client, &mut encoder, &shared, text).await?,
                                Err(error) => {
                                    warn!(%error, "an inflated gateway payload is not UTF-8; closing so the client reconnects uncompressed");
                                    shared.upstream_inflate_failed.store(true, Ordering::Relaxed);
                                    break;
                                }
                            },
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
                    message if !identified && client_opens_session(&message, encoding) => {
                        identified = true;

                        while commands.try_recv().is_ok() {}

                        forward_outbound(&mut server, &shared, message, encoding).await?;
                    }
                    message @ (Message::Text(_) | Message::Binary(_)) => {
                        forward_outbound(&mut server, &shared, message, encoding).await?;
                    }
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
                encoding: GatewayEncoding::Json,
                compression: Some(TransportCompression::ZstdStream),
                inflate_upstream: true,
                upstream_query: "encoding=json&v=9&compress=zlib-stream".into(),
            }
        );
        assert_eq!(
            plan("gateway-us-east1-b.discord.gg", "v=9&encoding=json"),
            GatewayPlan::Bridge {
                encoding: GatewayEncoding::Json,
                compression: None,
                inflate_upstream: true,
                upstream_query: "v=9&encoding=json&compress=zlib-stream".into(),
            }
        );
    }

    #[test]
    fn etf_gateway_is_bridged_too() {
        assert_eq!(
            plan(
                "gateway.discord.gg",
                "encoding=etf&v=9&compress=zlib-stream"
            ),
            GatewayPlan::Bridge {
                encoding: GatewayEncoding::Etf,
                compression: Some(TransportCompression::ZlibStream),
                inflate_upstream: true,
                upstream_query: "encoding=etf&v=9&compress=zlib-stream".into(),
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
                    encoding: GatewayEncoding::Json,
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
            plan("gateway.discord.gg", "encoding=msgpack&v=9"),
            GatewayPlan::Passthrough(PassthroughReason::UnsupportedEncoding("msgpack".into()))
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
