---
paths:
  - crates/vibecord-proxy/src/authority.rs
  - crates/vibecord-proxy/src/crypto.rs
---

# The interception authority

- `CertificateAuthority` keeps only its private key on disk (`authority.key.pem`, mode 0600) and
  rebuilds the CA certificate on every launch from fixed parameters, so a changed surface takes
  effect without regenerating the key.
- The CA carries name constraints for `Surface::certificate_domains()` and `pathLen 0`: even a
  leaked key cannot vouch for a host outside Discord's domains or mint another CA. `permits`
  refuses to issue a leaf outside the constraints before the TLS client would.
- Trust comes only from the per-launch `trust-bundle.pem` handed to Phoenix through
  `SSL_CERT_FILE` (`launch.md`), never from the system store.
- One leaf key per run signs every leaf; leaves are cached per host for the run.
- `crypto::provider()` is the only place a rustls `CryptoProvider` is chosen (ring today: no
  cmake, no post-quantum key exchange). The upstream client (`upstream.rs`) and the downstream
  server config (`authority.rs`) both take it. Moving off ring is open in `docs/QUALITY.md`.
