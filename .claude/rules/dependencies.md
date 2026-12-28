---
paths:
  - "**/Cargo.toml"
  - Cargo.lock
---

# Dependencies

- Every third-party dependency is declared once in the root `[workspace.dependencies]` with a full
  three-part version (`serde = "1.0.230"`) and `default-features = false` whenever its defaults
  carry more than vibecord uses. Member crates write `name.workspace = true` and add only the
  features they need (the proxy's dev-dependency on `tokio-tungstenite` adds `handshake` for the
  test client). Workspace crates are listed there by path too.
- A new dependency gets the latest published version, looked up with `cargo search` or `cargo add`
  at that moment, never recalled from memory.
- **Pure Rust first.** A crate that links or builds a C library is used only where no Rust
  alternative covers the need, and features that switch a crate to a C backend stay off. Nothing
  in the tree builds C. `cc` is in the lock file for two crates under the installer's window that never
  compile with it here (`wayland-backend`, only with a feature that is off, and Android's
  `android-activity`); `cargo tree -i cc --target all` must name no other. The choices that keep it so:

  | Need | Choice | Why |
  |---|---|---|
  | TLS | `rustls` and `tokio-rustls` without default features, on `rustls-graviola` | `ring` builds C through `cc` and `aws-lc` needs cmake; graviola is Rust and assembly. It needs AES, SSSE3, AVX, AVX2, ADX, BMI2 and PCLMULQDQ on x86-64 (the `cpu` doctor probe) |
  | Certificates | `rcgen` with only `pem`, signing through `signing::EcdsaKey` (graviola ECDSA P-384) | rcgen's `crypto` feature means ring or aws-lc |
  | Upstream roots | `webpki-roots` | bundled, not the system store |
  | zlib-stream | `flate2` with `rust_backend` | no `zlib`/`zlib-ng` |
  | zstd | none at runtime: the bridge writes raw blocks; `ruzstd` decodes in tests | no `zstd-sys` |
  | Config edits | `toml_edit` (defaults: `parse`, `display`) | keeps the user's comments when the panel saves |
  | Desktop notifications | `zbus` without default features, on `tokio` | pure Rust D-Bus; no `libdbus` |
  | Local time zone | `jiff` with `std`, `tz-system`, `tzdb-zoneinfo`, and `tzdb-bundle-platform` for Windows, which has no zone data of its own | `time`'s local offset is refused in multi-threaded processes such as the proxy |
  | Standard emojis | `emojis` without default features, with `unicode-segmentation` | a pure Rust lookup table; a grapheme cluster is one emoji |
  | User regular expressions | `regex` with `std`, `unicode` | |
  | x86-64 relocation | `iced-x86` with `decoder`, `encoder`, `block_encoder` only | |
  | Images (Petpet) | `png` (defaults), `gif` with `std`, `color_quant` | both pure Rust (`fdeflate`/`miniz_oxide`, `weezl`); `png`'s `zlib-rs` feature stays off |
  | MD5 | `md-5` without default features | only for the token Navidrome's Subsonic login asks for; nothing of vibecord's own relies on MD5 |
  | S3 signing and unguessable names (File Upload) | HMAC-SHA256, SHA-256 and randomness from `graviola` | SigV4 is a page of code over the crypto provider already in the tree (`file_upload/sigv4.rs`, tested against AWS's published examples) |
  | Sync encryption | XChaCha20-Poly1305, SHA-256 and randomness from `graviola`; `argon2` with only `alloc` | one crypto provider for TLS and sealing; argon2 is pure Rust |
  | Windows system calls | `windows-sys`; `windows` where COM is needed | Microsoft's own bindings, only the features used, only on Windows |
  | Windows settings panel | `webview2-com` | bindings to the system's WebView2 runtime |
  | Installer window | `eframe` with `glow`, `wayland`, `x11`, `clipboard`, `default_fonts` | links no system library, so it runs where it was not built; GPUI needs several |
  | Source archive | `tar` with `flate2` | |
  | Sync passphrase prompt | `rpassword` | reads from the terminal without echo, through `libc` only |
  | Sync server HTTP | `hyper` `http1` server and client, `hyper-util` `tokio` | the same stack as the proxy |

- `libc` is the one system interface, for the shim's interposition, the hook engine's `mmap` and
  `mprotect`, and signals.
- No `repository`, `authors`, `homepage` or `rust-version` fields, and no personal details in any
  manifest. Every crate sets `version`, `edition` and `publish` from `[workspace.package]`.
