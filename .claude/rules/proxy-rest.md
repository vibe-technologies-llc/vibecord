---
paths:
  - crates/vibecord-proxy/src/exchange.rs
  - crates/vibecord-proxy/src/upstream.rs
  - crates/vibecord-proxy/src/upload.rs
  - crates/vibecord-proxy/src/lib.rs
  - crates/vibecord-proxy/src/error.rs
---

# The REST exchange

- Connections arrive as raw TLS on Linux (`Proxy::run`) and inside an HTTP `CONNECT` on Windows
  (`Proxy::run_connect`, `windows.md`); from the TLS handshake on they are the same.
- The proxy reads the SNI, issues a leaf for it and terminates TLS with ALPN `http/1.1` only, so
  every request is visible as HTTP/1.1.
- Header name case is preserved both ways (`preserve_header_case` on the hyper server and
  client builders). Cloudflare in front of the gateway answers a WebSocket upgrade carrying a
  lowercase `origin` with `403`, while Phoenix sends `Origin`; lowercasing headers, as hyper does
  by default, kept the real client off the gateway. `header_case_is_preserved_both_ways` covers it.
- `VIBECORD_LOG=vibecord_proxy=debug` logs every request (method, host, path, content type),
  every request a plugin answered without Discord (`answered by a plugin`, with its status),
  every upgrade with its gateway plan, and an upgrade upstream refused with its status.
- Each client connection owns one upstream TLS connection (webpki roots). HTTP/1.1 is sequential,
  so its `Mutex<Option<SendRequest>>` is never contended; a closed upstream is reconnected before
  the next request.
- `Alt-Svc` is stripped from every response so the client never tries HTTP/3: QUIC would bypass
  the proxy.
- Header hooks run first on every request, upgrades included, and never buffer.
- A request body is buffered only when a plugin `wants_request` it **and** it is
  `application/json` (limit 16 MiB). Non-JSON requests still run the hooks with `body: None`, so
  plugins can answer them locally (Sentry envelopes). Multipart bodies are not parsed: Phoenix
  builds them only for feedback reports, and sends files through upload URLs (`surface.md`).
- A response body is buffered only when a plugin `wants_response`; the request then asks upstream
  for `accept-encoding: identity`. Unchanged bodies are forwarded byte for byte; rewritten ones
  get a fresh `content-length`.
- `RequestFlow::Respond` answers without opening anything upstream, with a JSON body or the raw
  bytes and content type of `SyntheticResponse::bytes` (a content type that is not a valid header
  value turns into a `502`). `RequestFlow::Fetch` holds
  the request while `Connection::settle` (`exchange.rs`) runs the plugin's fetches through `Fetcher` (Discord
  fetches carry that request's headers after the header hooks), at most four rounds per plugin
  (`MAX_REQUEST_ROUNDS`) of eight (`MAX_FETCHES_PER_ROUND`, shared with background work), all
  within six seconds of the request (`REQUEST_FETCH_BUDGET`; a slow host then passes the
  request on to the later plugins and Discord), and then forwards or answers as
  `on_request_fetched` decides; `request_hooks_answer_from_their_own_requests`
  covers it.
- **Files streamed to another host** (`upload.rs`). Every request under `UPLOAD_PATH`
  (`/.vibecord/uploads/`, on any intercepted host) is answered here and never forwarded, claimed
  by a plugin or not (`404`), so a file meant for the user's host cannot reach Discord because a
  plugin was turned off meanwhile. It is taken before the header, body and response hooks, so its
  body is never buffered, not even one sent as `application/json`. `PluginHost::upload` names the
  destination, headers and framing (`UploadFraming::Raw`, or `FilePart`, one multipart file part
  written around the body); the proxy opens a connection of its own under the rules of
  `Fetch::server` or `Fetch::loopback`, builds the headers from nothing (nothing Phoenix sent is
  copied; the plugin sees only its content type and length), follows no redirect and pipes frame by
  frame, so a slow host holds the client back. Connecting may take 20 s, the file may stand still
  for 60 s, and the host has 5 minutes after the last byte to answer; there is no total limit. The
  answer (at most 1 MiB) goes to `on_uploaded`, whose response the client gets. A success before
  the whole file was read counts as a failure (`AnsweredEarly`). The connection's task is aborted
  when the exchange is dropped, so a client that goes away ends the upload. A `Content-Range` is
  refused: only whole files are taken.
- Two routes belong to the vibecord application (`app.md`): the user command-index response is
  always buffered and extended, and `POST /interactions` is always buffered so interactions with
  vibecord are answered locally; other interactions are forwarded byte for byte.
- WebSocket upgrades to a gateway host go to the bridge (`proxy-gateway.md`); any other upgrade is
  relayed raw.
- Any failure becomes a `502` for that request; it never takes the connection's other requests
  down.

## Tests

`tests/end_to_end.rs` runs a fake TLS Discord (REST and a WebSocket gateway) behind the real
proxy, with a client that trusts only the vibecord authority, and decodes the zstd stream with
ruzstd. `tests/file_upload.rs` streams a 96 MiB file through File Upload to a fake host that holds back,
and covers a refusing host and a client that disconnects. A change to the exchange or the bridge gets a case there.
