---
paths:
  - crates/vibecord-proxy/src/gateway.rs
  - crates/vibecord-proxy/src/codec.rs
  - crates/vibecord-proxy/src/etf.rs
---

# The gateway bridge

`GatewayPlan::for_request` decides from the surface: a gateway host, the JSON or ETF encoding
(`GatewayEncoding`, named by `bridged_encoding` and `etf_encoding`) and a compression the bridge
can re-frame are bridged. Anything else is `Passthrough` with its reason (not a gateway host,
such as the QR-login gateway; another encoding; an unknown compression) and is relayed untouched,
per fail-open.

Upstream, a bridge replaces the client's `compress` parameter with
`surface.gateway_query.upstream_compression` (default `zlib-stream`) and inflates each binary
frame with one `ZlibInflater` per connection, emitting a payload once the buffered bytes end in
the sync flush. On the live gateway that is 61 KB on the wire for 347 KB of payload through READY;
`gateway bridge closed` logs both totals at debug. `zstd-stream` is not asked for upstream:
ruzstd's `FrameDecoder` keeps a whole window of decoded output back until more input arrives, so
it cannot hand over a message as soon as it lands. If inflating fails the bridge closes both
sides and sets `Shared::upstream_inflate_failed`, so the client's reconnect and every later one
asks upstream for plain text. An empty `upstream_compression`, or a name the surface does not map
to `zlib-stream`, also keeps upstream plain.

Downstream the bridge re-frames into whatever the client asked for:

- `zstd-stream`: one frame header (no content size, window log 17), then every payload as raw
  blocks of at most 128 KiB, never a last block. No compression is done, which keeps it pure Rust
  and cheap; the client is on loopback. Phoenix decodes it.
- `zlib-stream`: one `flate2` deflater for the connection, each payload ending in a sync flush
  (`00 00 ff ff`), which is what the client splits messages on.
- No `compress` parameter: `GatewayEncoder::Plain`, text frames as received (binary frames on an
  ETF bridge).

An ETF bridge keeps ETF on both sides and translates only for the plugins (`etf.rs`): each
upstream payload is decoded to JSON for `inbound`, and forwarded as its original bytes when no
plugin changed it; a rewritten frame is encoded back with the key style the payload used (atoms
or binaries, `EtfKeys`), and injected replies with the style last seen upstream. Client commands
arrive as binary frames and go through `outbound` the same way. Decoding maps `true`/`false`/`nil`
atoms to JSON, other atoms and binaries to strings, `SMALL_BIG`/`LARGE_BIG` to 64-bit integers
(snowflakes stay numbers) and tuples to arrays; a payload it cannot read (compressed terms,
integers past 64 bits, non-UTF-8 binaries) is forwarded untouched without plugins. Encoding writes
strings as binaries, so a plugin's rewrite can turn an atom value or a number-typed id into a
string; Phoenix speaks JSON, so no client has been seen relying on either.

Frames go through `PluginHost::inbound` and `outbound` (`plugin-host.md`) one by one, so a
replacement or dropped event never reorders the rest. Between them the bridge writes the
dispatches the vibecord application publishes (`app.md`), with the last real sequence number.

Upstream, every bridge also subscribes to the application's command feed
(`App::send_upstream`, fed by plugins' `Effect::Gateway`) and sends each command as
`{"op", "d"}` through `outbound`, so other plugins rewrite it as they would the client's own
(an ETF bridge encodes it with the key style last seen upstream). It does so only once the
client has sent its IDENTIFY or RESUME on that connection, so nothing reaches Discord before
the session is open; commands that arrived before it are dropped then, since they were built
for a session that is gone (a presence from before a reconnect would undo the client's own).
