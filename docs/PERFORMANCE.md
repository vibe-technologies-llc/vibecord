# Performance

## Gateway

- [M] **Compressed upstream gateway.** The bridge drops `compress` upstream, so Discord sends plain
  JSON: READY is about 1 MB on the wire instead of about 150 KB. Ask upstream for `zstd-stream`
  and decode it in `codec.rs` with a pure-Rust streaming decoder that keeps the window across
  frames, falling back to the uncompressed request if the decoder fails. **Done when** the bridge
  requests and decodes a compressed upstream in `tests/end_to_end.rs` and the bytes received for
  READY drop accordingly against the real gateway.
