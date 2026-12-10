# Quality

## Dependencies

- [M] **Drop `ring`'s C build.** `ring` (pulled in by `rustls`, `rustls-webpki` and `rcgen`) is
  the one crate that compiles C and assembly through `cc`, against the pure-Rust rule in
  `.claude/rules/dependencies.md`. Move the rustls provider in `crypto::provider()` to a pure-Rust
  one (`rustls-graviola`, Rust and assembly with no C), and sign the authority and leaves in
  `authority.rs` through `rcgen`'s external signing-key support backed by a RustCrypto `p256` key,
  keeping the on-disk `authority.key.pem` loadable (a migration if its encoding changes). **Done
  when** `cargo tree -i cc --target all` prints nothing, `tests/end_to_end.rs` passes, an existing
  authority key still loads, and `dependencies.md` drops the exception.

## Plugins

- [S] **Hosts and routes inside plugins.** NoTrack matches Sentry by a `sentry.io` constant and
  FakeNitro writes `cdn.discordapp.com` and `media.discordapp.net` links, against the invariant
  that Phoenix knowledge lives in `vibecord-surface`; NoTrack and HideClientMods also each keep
  their own `TELEMETRY_ROUTES`. Give plugins the hosts through the surface (or a setting with
  that default) and move the telemetry routes into `routes.rs`. **Done when** no Discord or Sentry
  host string remains in `vibecord-plugins/src` outside tests and both plugins share one
  telemetry predicate.

## Checks

- [S] **Comment check.** "No comments" (`.claude/rules/style.md`) is only prose. Add a check that
  fails on `//`, `/*` or `#` comments in `*.rs` and `*.toml` outside `target/`, and run it from a
  `PostToolUse` hook in `.claude/settings.json` on edited files. **Done when** an edit that adds a
  comment is rejected and `style.md` names the check instead of restating the rule.
