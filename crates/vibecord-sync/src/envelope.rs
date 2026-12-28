use std::{collections::BTreeMap, fmt};

use argon2::{Algorithm, Argon2, Params, Version};
use graviola::aead::XChaCha20Poly1305;
use serde::{Deserialize, Serialize};

use crate::{RandomError, Snapshot, decode, encode, random_bytes};

pub const FORMAT: u32 = 1;
const ARGON2ID: &str = "argon2id";
const MEMORY_KIB: u32 = 64 * 1024;
const ITERATIONS: u32 = 3;
const PARALLELISM: u32 = 1;
const LARGEST_MEMORY_KIB: u32 = 1024 * 1024;
const MOST_ITERATIONS: u32 = 16;
const MOST_PARALLELISM: u32 = 16;
const SALT_BYTES: usize = 16;
const KEY_BYTES: usize = 32;
const NONCE_BYTES: usize = 24;
const TAG_BYTES: usize = 16;

#[derive(Debug, thiserror::Error)]
pub enum CryptoError {
    #[error(transparent)]
    Random(#[from] RandomError),
    #[error("the settings were sealed in format {found}, and this vibecord reads format {FORMAT}")]
    UnknownFormat { found: u32 },
    #[error("the key derivation `{found}` is not argon2id")]
    UnknownKdf { found: String },
    #[error(
        "the key derivation asks for {memory_kib} KiB, {iterations} passes and {parallelism} lanes, more than vibecord allows"
    )]
    KdfTooCostly {
        memory_kib: u32,
        iterations: u32,
        parallelism: u32,
    },
    #[error("the key derivation's parameters are invalid: {0}")]
    KdfParameters(argon2::Error),
    #[error("deriving the key failed: {0}")]
    Derive(argon2::Error),
    #[error("the {field} is not valid base64")]
    Encoding {
        field: &'static str,
        #[source]
        source: base64::DecodeError,
    },
    #[error("the {field} has {found} bytes where {expected} were expected")]
    Length {
        field: &'static str,
        found: usize,
        expected: usize,
    },
    #[error(
        "the settings could not be decrypted: the passphrase is wrong or the copy was tampered with"
    )]
    Decrypt,
    #[error("the decrypted settings are not vibecord's")]
    Contents(#[source] serde_json::Error),
}

#[derive(Clone, PartialEq, Eq)]
pub struct SyncKey([u8; KEY_BYTES]);

impl SyncKey {
    pub fn from_encoded(text: &str) -> Result<Self, CryptoError> {
        Ok(Self(exact("key", text)?))
    }

    pub fn encoded(&self) -> String {
        encode(&self.0)
    }
}

impl fmt::Debug for SyncKey {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("SyncKey(..)")
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct KdfParams {
    pub algorithm: String,
    pub memory_kib: u32,
    pub iterations: u32,
    pub parallelism: u32,
    pub salt: String,
}

impl KdfParams {
    pub fn fresh() -> Result<Self, CryptoError> {
        Ok(Self {
            algorithm: ARGON2ID.to_owned(),
            memory_kib: MEMORY_KIB,
            iterations: ITERATIONS,
            parallelism: PARALLELISM,
            salt: encode(&random_bytes::<SALT_BYTES>()?),
        })
    }

    pub fn derive(&self, passphrase: &str) -> Result<SyncKey, CryptoError> {
        if self.algorithm != ARGON2ID {
            return Err(CryptoError::UnknownKdf {
                found: self.algorithm.clone(),
            });
        }

        if self.memory_kib > LARGEST_MEMORY_KIB
            || self.iterations > MOST_ITERATIONS
            || self.parallelism > MOST_PARALLELISM
        {
            return Err(CryptoError::KdfTooCostly {
                memory_kib: self.memory_kib,
                iterations: self.iterations,
                parallelism: self.parallelism,
            });
        }

        let salt: [u8; SALT_BYTES] = exact("salt", &self.salt)?;
        let params = Params::new(
            self.memory_kib,
            self.iterations,
            self.parallelism,
            Some(KEY_BYTES),
        )
        .map_err(CryptoError::KdfParameters)?;
        let mut key = [0; KEY_BYTES];

        Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
            .hash_password_into(passphrase.as_bytes(), &salt, &mut key)
            .map_err(CryptoError::Derive)?;

        Ok(SyncKey(key))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct Envelope {
    pub format: u32,
    pub kdf: KdfParams,
    pub nonce: String,
    pub ciphertext: String,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub struct SavedDocument {
    pub written_at_ms: i64,
    pub document: serde_json::Value,
}

pub type Documents = BTreeMap<String, SavedDocument>;

#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize)]
pub struct Contents {
    pub generation: u64,
    pub written_at_ms: i64,
    pub plugins: Snapshot,
    #[serde(default)]
    pub documents: Documents,
}

fn exact<const N: usize>(field: &'static str, text: &str) -> Result<[u8; N], CryptoError> {
    let bytes = decode(text).map_err(|source| CryptoError::Encoding { field, source })?;

    bytes
        .try_into()
        .map_err(|bytes: Vec<u8>| CryptoError::Length {
            field,
            found: bytes.len(),
            expected: N,
        })
}

fn associated_data(user_id: &str, kdf: &KdfParams) -> Vec<u8> {
    format!("vibecord-sync/{FORMAT}/{user_id}/{}", kdf.salt).into_bytes()
}

pub(crate) fn encrypt(
    key: &SyncKey,
    associated_data: &[u8],
    mut plaintext: Vec<u8>,
) -> Result<(String, String), RandomError> {
    let nonce = random_bytes::<NONCE_BYTES>()?;
    let mut tag = [0; TAG_BYTES];

    XChaCha20Poly1305::new(key.0).encrypt(&nonce, associated_data, &mut plaintext, &mut tag);
    plaintext.extend_from_slice(&tag);

    Ok((encode(&nonce), encode(&plaintext)))
}

pub(crate) fn decrypt(
    key: &SyncKey,
    associated_data: &[u8],
    nonce: &str,
    ciphertext: &str,
) -> Result<Vec<u8>, CryptoError> {
    let nonce: [u8; NONCE_BYTES] = exact("nonce", nonce)?;
    let mut sealed = decode(ciphertext).map_err(|source| CryptoError::Encoding {
        field: "ciphertext",
        source,
    })?;

    if sealed.len() < TAG_BYTES {
        return Err(CryptoError::Decrypt);
    }

    let tag = sealed.split_off(sealed.len() - TAG_BYTES);

    XChaCha20Poly1305::new(key.0)
        .decrypt(&nonce, associated_data, &mut sealed, &tag)
        .map_err(|_| CryptoError::Decrypt)?;

    Ok(sealed)
}

pub fn seal(
    key: &SyncKey,
    kdf: &KdfParams,
    user_id: &str,
    contents: &Contents,
) -> Result<Envelope, CryptoError> {
    let plaintext = serde_json::to_vec(contents).map_err(CryptoError::Contents)?;
    let (nonce, ciphertext) = encrypt(key, &associated_data(user_id, kdf), plaintext)?;

    Ok(Envelope {
        format: FORMAT,
        kdf: kdf.clone(),
        nonce,
        ciphertext,
    })
}

pub fn open(key: &SyncKey, user_id: &str, envelope: &Envelope) -> Result<Contents, CryptoError> {
    if envelope.format != FORMAT {
        return Err(CryptoError::UnknownFormat {
            found: envelope.format,
        });
    }

    let plaintext = decrypt(
        key,
        &associated_data(user_id, &envelope.kdf),
        &envelope.nonce,
        &envelope.ciphertext,
    )?;

    serde_json::from_slice(&plaintext).map_err(CryptoError::Contents)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn cheap() -> KdfParams {
        KdfParams {
            memory_kib: 64,
            iterations: 1,
            ..KdfParams::fresh().unwrap()
        }
    }

    fn contents() -> Contents {
        Contents {
            generation: 3,
            written_at_ms: 1_765_400_000_000,
            plugins: serde_json::from_value(json!({ "read-all": { "enabled": true } })).unwrap(),
            documents: Documents::new(),
        }
    }

    #[test]
    fn a_sealed_copy_opens_only_with_its_passphrase_and_account() {
        let kdf = cheap();
        let key = kdf.derive("correct horse").unwrap();

        let envelope = seal(&key, &kdf, "100", &contents()).unwrap();
        let wrong = kdf.derive("wrong horse").unwrap();

        assert_eq!(open(&key, "100", &envelope).unwrap(), contents());
        assert!(matches!(
            open(&wrong, "100", &envelope),
            Err(CryptoError::Decrypt)
        ));
        assert!(matches!(
            open(&key, "200", &envelope),
            Err(CryptoError::Decrypt)
        ));
        assert!(!envelope.ciphertext.contains("read-all"));
    }

    #[test]
    fn a_changed_byte_or_salt_is_refused() {
        let kdf = cheap();
        let key = kdf.derive("pass").unwrap();

        let envelope = seal(&key, &kdf, "100", &contents()).unwrap();

        let mut flipped = decode(&envelope.ciphertext).unwrap();

        flipped[0] ^= 1;

        let tampered = Envelope {
            ciphertext: encode(&flipped),
            ..envelope.clone()
        };
        let resalted = Envelope {
            kdf: KdfParams {
                salt: encode(&[7; SALT_BYTES]),
                ..envelope.kdf.clone()
            },
            ..envelope.clone()
        };

        assert!(matches!(
            open(&key, "100", &tampered),
            Err(CryptoError::Decrypt)
        ));
        assert!(matches!(
            open(&key, "100", &resalted),
            Err(CryptoError::Decrypt)
        ));
    }

    #[test]
    fn the_derivation_refuses_what_a_server_should_not_ask_for() {
        let greedy = KdfParams {
            memory_kib: LARGEST_MEMORY_KIB + 1,
            ..cheap()
        };
        let other = KdfParams {
            algorithm: "scrypt".into(),
            ..cheap()
        };

        assert!(matches!(
            greedy.derive("p"),
            Err(CryptoError::KdfTooCostly { .. })
        ));
        assert!(matches!(
            other.derive("p"),
            Err(CryptoError::UnknownKdf { .. })
        ));
    }

    #[test]
    fn the_same_passphrase_and_salt_give_the_same_key() {
        let kdf = cheap();

        assert_eq!(kdf.derive("p").unwrap(), kdf.derive("p").unwrap());
        assert_ne!(kdf.derive("p").unwrap(), kdf.derive("q").unwrap());
    }

    #[test]
    fn keys_round_trip_and_never_print() {
        let key = cheap().derive("p").unwrap();

        assert_eq!(SyncKey::from_encoded(&key.encoded()).unwrap(), key);
        assert_eq!(format!("{key:?}"), "SyncKey(..)");
    }
}
