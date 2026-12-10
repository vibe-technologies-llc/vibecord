# Bugs

## REST exchange

- [M] **Multipart message bodies bypass plugins.** A message sent with files may be
  `multipart/form-data` with a `payload_json` part, and `exchange.rs` only buffers
  `application/json`, so ClearURLs, FakeNitro, NoReplyMention and AnonymiseFileNames never see
  those messages. First capture what Phoenix actually sends for an upload (it may use the
  attachments upload-URL flow instead), then parse `payload_json` and the file parts' names in the
  exchange and hand plugins the same `RestRequest` they get for JSON. **Done when** a test in
  `tests/end_to_end.rs` sends a multipart message whose link, emoji and file name come out
  rewritten, and the upload shape Phoenix uses is recorded in `.claude/rules/surface.md`.
