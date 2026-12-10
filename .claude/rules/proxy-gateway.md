---
paths:
  - crates/vibecord-proxy/src/gateway.rs
  - crates/vibecord-proxy/src/codec.rs
---

# The gateway bridge

`GatewayPlan::for_request` decides from the surface: a gateway host, the JSON encoding and a
compression the bridge can re-frame are bridged. Anything else is `Passthrough` with its reason
(not a gateway host, such as the QR-login gateway; an encoding other than JSON; an unknown
compression) and is relayed untouched, per fail-open.

A bridge drops the `compress` parameter upstream, so Discord sends plain JSON text frames, and
re-frames downstream into whatever the client asked for:

- `zstd-stream`: one frame header (no content size, window log 17), then every payload as raw
  blocks of at most 128 KiB, never a last block. No compression is done, which keeps it pure Rust
  and cheap. That the real client decodes it is still to be seen (`docs/VERIFICATION.md`).
- `zlib-stream`: one `flate2` deflater for the connection, each payload ending in a sync flush
  (`00 00 ff ff`), which is what the client splits messages on.
- No `compress` parameter: `GatewayEncoder::Plain`, text frames as received.

Frames go through `PluginHost::inbound` and `outbound` (`plugin-host.md`) one by one, so a
replacement or dropped event never reorders the rest. Asking upstream for a compressed stream is
open in `docs/PERFORMANCE.md`.
