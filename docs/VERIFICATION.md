# Verification

Built and tested headless, never seen in the real client. Each check runs against the user's
Phoenix, so it needs their go-ahead to close and relaunch Discord; the `live-check` skill covers
everything short of that.

## Network layer

- [S] **First run against real Phoenix.** The chain is proven with the fake upstream in
  `crates/vibecord-proxy/tests/end_to_end.rs` and with curl through the real launcher
  (`live-check`), not with Phoenix itself. Launch it with `vibecord run` and watch
  `VIBECORD_LOG=info,vibecord_proxy=debug`. **Done when** Phoenix logs in through the proxy
  trusting only the per-launch bundle, decodes the raw-block `zstd-stream` the bridge writes,
  renders MessageLogger's tombstone and edit history on a deleted and an edited message, and the
  facts learned go into `.claude/rules/surface.md`.
