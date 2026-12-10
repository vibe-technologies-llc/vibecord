---
paths:
  - crates/vibecord-proxy/**
---

# The proxy

## Authority

`CertificateAuthority` keeps only the private key on disk and rebuilds the CA certificate on every launch from fixed
parameters. Trust comes from the per-launch `trust-bundle.pem` handed to Phoenix through `SSL_CERT_FILE`, never from
the system store. The CA carries name constraints for `Surface::certificate_domains()` and `pathLen 0`; `permits`
refuses to issue outside them. One leaf key per run signs every leaf; leaves are cached per host.
`crypto::provider()` is the only place a rustls `CryptoProvider` is chosen (ring: no C toolchain, no post-quantum key
exchange).

## REST exchange (`exchange.rs`)

- Client-side ALPN is `http/1.1` only. Each client connection owns one upstream connection; HTTP/1.1 is sequential,
  so the `Mutex<Option<SendRequest>>` is never contended. A closed upstream is reconnected before the next request.
- `Alt-Svc` is stripped from every response so the client never tries HTTP/3 (QUIC would bypass the proxy).
- Header hooks run first on every request, upgrades included, and never buffer.
- A request body is buffered only when a plugin `wants_request` it **and** it is `application/json` (limit 16 MiB).
  Non-JSON requests still run hooks with `body: None`, so plugins can answer them locally (Sentry envelopes).
  Multipart bodies are not parsed.
- A response body is buffered only when a plugin `wants_response`; the request then asks upstream for
  `accept-encoding: identity`. Unchanged bodies are forwarded byte for byte; rewritten ones get a fresh
  `content-length`.
- Any failure becomes a `502` for that request; it never takes the connection's other requests down.

## Gateway (`gateway.rs`, `codec.rs`)

`GatewayPlan::for_request` decides from the surface. A bridge drops the `compress` parameter upstream, so Discord
sends plain JSON text frames, and re-frames downstream into whatever the client asked for:

- `zstd-stream`: one frame header (no content size, window log 17), then every payload as raw blocks of at most
  128 KiB, never a last block. No compression is done, which keeps it pure Rust and cheap.
- `zlib-stream`: one `flate2` deflater for the connection, each payload ending in a sync flush (`00 00 ff ff`).

`PluginHost::inbound` peeks at `op`/`t`/`s` with borrowed `RawValue`s; a dispatch that neither `Session` observes nor
any plugin wants is forwarded as the original text. `PluginHost::outbound` forces `compress: false` in IDENTIFY,
because the bridge owns compression. Replacement events keep the original sequence number.

## Tests

`tests/end_to_end.rs` runs a fake TLS Discord (REST and WebSocket gateway) behind the real proxy, with a client that
trusts only the vibecord authority, and decodes the zstd stream with ruzstd.
