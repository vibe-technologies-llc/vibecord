use std::sync::Arc;

use rustls::crypto::CryptoProvider;

#[expect(
    deprecated,
    reason = "ring is the provider without a C toolchain dependency; post-quantum key exchange needs aws-lc-rs"
)]
pub fn provider() -> Arc<CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}
