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
