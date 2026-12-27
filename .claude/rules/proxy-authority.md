---
paths:
  - crates/vibecord-proxy/src/authority.rs
  - crates/vibecord-proxy/src/crypto.rs
  - crates/vibecord-proxy/src/signing.rs
---

# The interception authority

- On Linux `CertificateAuthority` keeps only its private key on disk (`authority.key.pem`, mode 0600) and
  rebuilds the CA certificate on every launch from fixed parameters, so a changed surface takes
  effect without regenerating the key.
- The CA carries name constraints for `Surface::certificate_domains()` and `pathLen 0`: even a
  leaked key cannot vouch for a host outside Discord's domains or mint another CA. `permits`
  refuses to issue a leaf outside the constraints before the TLS client would.
- On Windows the authority is `ephemeral`: a key that is never written, valid seven days, trusted
  through the user's root store for the run (`windows.md`).
- On Linux trust comes only from the per-launch `trust-bundle.pem` handed to Phoenix through
  `SSL_CERT_FILE` (`launch.md`), never from the system store.
- One leaf key per run signs every leaf; leaves are cached per host for the run.
- Keys are ECDSA P-384 in PKCS#8 PEM, the format rcgen's ring backend wrote before, so keys from
  older installs load unchanged (`loads_a_key_written_by_the_ring_backed_build` reads
  `tests/fixtures/ring-authority.key.pem`, and the real key loaded live). `signing::EcdsaKey`
  implements rcgen's `SigningKey` on graviola; rcgen without `crypto` cannot derive serials, so
  every certificate gets 16 random bytes from `random_serial`.
- `crypto::provider()` is the only place a rustls `CryptoProvider` is chosen
  (`rustls_graviola::default_provider()`). The upstream client (`upstream.rs`) and the downstream
  server config (`authority.rs`) both take it. `missing_cpu_features()` lists what graviola needs
  and the CPU lacks; `vibecord run` refuses and `doctor` fails on a non-empty list.
