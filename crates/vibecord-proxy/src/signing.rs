use base64::{Engine, engine::general_purpose::STANDARD};
use graviola::{
    hashing::Sha384,
    signing::ecdsa::{P384, SigningKey},
};
use rcgen::{PKCS_ECDSA_P384_SHA384, PublicKeyData, SerialNumber, SignatureAlgorithm};
use rustls::pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer, pem::PemObject};

const PKCS8_CAPACITY: usize = 512;
const SPKI_CAPACITY: usize = 256;
const SIGNATURE_CAPACITY: usize = 128;
const UNCOMPRESSED_POINT_LEN: usize = 97;
const PEM_LINE_LEN: usize = 64;
const PEM_BEGIN: &str = "-----BEGIN PRIVATE KEY-----\n";
const PEM_END: &str = "-----END PRIVATE KEY-----\n";
const SERIAL_LEN: usize = 16;
const POSITIVE_INTEGER_MASK: u8 = 0x7F;

#[derive(Debug, thiserror::Error)]
pub enum KeyError {
    #[error("generating an ECDSA P-384 key failed")]
    Generate(#[source] graviola::Error),
    #[error("the key is not PEM-encoded PKCS#8")]
    Pem(#[source] rustls::pki_types::pem::Error),
    #[error("the key is not an ECDSA P-384 PKCS#8 key")]
    Decode(#[source] graviola::Error),
    #[error("encoding the key failed")]
    Encode(#[source] graviola::Error),
    #[error("drawing a random certificate serial number failed")]
    Serial(#[source] graviola::Error),
}

pub fn random_serial() -> Result<SerialNumber, KeyError> {
    let mut serial = [0; SERIAL_LEN];

    graviola::random::fill(&mut serial).map_err(KeyError::Serial)?;
    serial[0] &= POSITIVE_INTEGER_MASK;

    Ok(SerialNumber::from_slice(&serial))
}

pub struct EcdsaKey {
    key: SigningKey<P384>,
    public_point: Vec<u8>,
}

impl EcdsaKey {
    pub fn generate() -> Result<Self, KeyError> {
        Self::from_signing_key(SigningKey::generate().map_err(KeyError::Generate)?)
    }

    pub fn from_pem(pem: &str) -> Result<Self, KeyError> {
        let der = PrivatePkcs8KeyDer::from_pem_slice(pem.as_bytes()).map_err(KeyError::Pem)?;

        Self::from_signing_key(
            SigningKey::from_pkcs8_der(der.secret_pkcs8_der()).map_err(KeyError::Decode)?,
        )
    }

    fn from_signing_key(key: SigningKey<P384>) -> Result<Self, KeyError> {
        let mut spki = [0; SPKI_CAPACITY];

        let spki = key.to_spki_der(&mut spki).map_err(KeyError::Encode)?;
        let public_point = spki[spki.len() - UNCOMPRESSED_POINT_LEN..].to_vec();

        Ok(Self { key, public_point })
    }

    pub fn pkcs8_der(&self) -> Result<PrivateKeyDer<'static>, KeyError> {
        let mut buffer = [0; PKCS8_CAPACITY];

        let der = self
            .key
            .to_pkcs8_der(&mut buffer)
            .map_err(KeyError::Encode)?;

        Ok(PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(der.to_vec())))
    }

    pub fn pkcs8_pem(&self) -> Result<String, KeyError> {
        let der = self.pkcs8_der()?;
        let encoded = STANDARD.encode(der.secret_der());
        let mut pem = String::from(PEM_BEGIN);

        for line in encoded.as_bytes().chunks(PEM_LINE_LEN) {
            pem.push_str(std::str::from_utf8(line).expect("base64 is ASCII"));
            pem.push('\n');
        }

        pem.push_str(PEM_END);

        Ok(pem)
    }
}

impl PublicKeyData for EcdsaKey {
    fn der_bytes(&self) -> &[u8] {
        &self.public_point
    }

    fn algorithm(&self) -> &'static SignatureAlgorithm {
        &PKCS_ECDSA_P384_SHA384
    }
}

impl rcgen::SigningKey for EcdsaKey {
    fn sign(&self, message: &[u8]) -> Result<Vec<u8>, rcgen::Error> {
        let mut signature = [0; SIGNATURE_CAPACITY];

        self.key
            .sign_asn1::<Sha384>(&[message], &mut signature)
            .map(<[u8]>::to_vec)
            .map_err(|_| rcgen::Error::RemoteKeyError)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RING_GENERATED: &str = include_str!("../tests/fixtures/ring-authority.key.pem");

    #[test]
    fn loads_a_key_written_by_the_ring_backed_build() {
        let key = EcdsaKey::from_pem(RING_GENERATED).unwrap();

        assert_eq!(key.public_point.len(), UNCOMPRESSED_POINT_LEN);
        assert_eq!(key.public_point[0], 0x04);
    }

    #[test]
    fn pem_round_trips() {
        let key = EcdsaKey::generate().unwrap();
        let pem = key.pkcs8_pem().unwrap();
        let reloaded = EcdsaKey::from_pem(&pem).unwrap();

        assert!(pem.starts_with(PEM_BEGIN));
        assert!(pem.lines().all(|line| line.len() <= PEM_LINE_LEN));
        assert_eq!(reloaded.public_point, key.public_point);
    }

    #[test]
    fn rejects_garbage() {
        assert!(matches!(
            EcdsaKey::from_pem("not a key"),
            Err(KeyError::Pem(_))
        ));
    }
}
