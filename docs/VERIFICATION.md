# Verification

Built and tested headless, never seen in the real client. The `live-check` skill covers the launch
path without Phoenix; a real run is `./target/debug/vibecord run` with Discord closed first.

## Network layer

- [S] **MessageLogger in the real client.** Phoenix logs in through the proxy and decodes the
  bridged `zstd-stream` (`.claude/rules/surface.md`), but no message has yet been edited or
  deleted in a channel it showed during a vibecord run. Watch one of each happen. **Done when**
  Phoenix renders the edit history under an edited message and the tombstone in place of a
  deleted one, and how it draws them (markdown `-#` subtext or raw text) is recorded in
  `.claude/rules/builtin-plugins.md`.
