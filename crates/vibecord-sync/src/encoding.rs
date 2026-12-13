use base64::{DecodeError, Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use graviola::hashing::{Hash, Sha256};

const TOKEN_BYTES: usize = 32;

#[derive(Debug, thiserror::Error)]
#[error("the system random source failed")]
pub struct RandomError(#[source] pub graviola::Error);

pub fn encode(bytes: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(bytes)
}

pub fn decode(text: &str) -> Result<Vec<u8>, DecodeError> {
    URL_SAFE_NO_PAD.decode(text)
}

pub fn random_bytes<const N: usize>() -> Result<[u8; N], RandomError> {
    let mut bytes = [0; N];

    graviola::random::fill(&mut bytes).map_err(RandomError)?;

    Ok(bytes)
}

pub fn random_token() -> Result<String, RandomError> {
    Ok(encode(&random_bytes::<TOKEN_BYTES>()?))
}

pub fn sha256(bytes: &[u8]) -> [u8; 32] {
    let mut digest = [0; 32];

    digest.copy_from_slice(Sha256::hash(bytes).as_ref());
    digest
}

pub fn challenge_of(verifier: &str) -> String {
    encode(&sha256(verifier.as_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_challenge_is_rfc_7636s_s256() {
        assert_eq!(
            challenge_of("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
    }

    #[test]
    fn tokens_are_fresh_and_url_safe() {
        let first = random_token().unwrap();
        let second = random_token().unwrap();

        assert_ne!(first, second);
        assert_eq!(first.len(), 43);
        assert!(
            first
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        );
        assert_eq!(decode(&first).unwrap().len(), TOKEN_BYTES);
    }
}
