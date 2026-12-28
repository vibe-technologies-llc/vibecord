use serde::{Deserialize, Serialize};

use crate::{
    RandomError, SyncKey, decode,
    envelope::{decrypt, encrypt},
    random_bytes,
};

const ID_BYTES: usize = 8;
const NAME_FORMAT: u32 = 1;
const NAME_BYTES: usize = 64;
const PADDING: u8 = 0;
const LONGEST_SEALED_FIELD: usize = 512;

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum DeviceNameError {
    #[error("a device name takes at most {NAME_BYTES} bytes, and this one has {found}")]
    TooLong { found: usize },
    #[error("a device name cannot hold control characters")]
    ControlCharacter,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceName(String);

impl DeviceName {
    pub fn parse(text: &str) -> Result<Option<Self>, DeviceNameError> {
        let name = text.trim();

        if name.len() > NAME_BYTES {
            return Err(DeviceNameError::TooLong { found: name.len() });
        }

        if name.chars().any(char::is_control) {
            return Err(DeviceNameError::ControlCharacter);
        }

        Ok((!name.is_empty()).then(|| Self(name.to_owned())))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct SealedName {
    pub nonce: String,
    pub ciphertext: String,
}

impl SealedName {
    pub fn is_storable(&self) -> bool {
        [&self.nonce, &self.ciphertext]
            .into_iter()
            .all(|field| field.len() <= LONGEST_SEALED_FIELD && decode(field).is_ok())
    }
}

pub fn random_device_id() -> Result<String, RandomError> {
    Ok(random_bytes::<ID_BYTES>()?
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

pub fn is_device_id(text: &str) -> bool {
    text.len() == ID_BYTES * 2
        && text
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

fn associated_data(user_id: &str, device: &str) -> Vec<u8> {
    format!("vibecord-sync/device-name/{NAME_FORMAT}/{user_id}/{device}").into_bytes()
}

pub fn seal_name(
    key: &SyncKey,
    user_id: &str,
    device: &str,
    name: &DeviceName,
) -> Result<SealedName, RandomError> {
    let mut padded = name.0.clone().into_bytes();

    padded.resize(NAME_BYTES, PADDING);

    let (nonce, ciphertext) = encrypt(key, &associated_data(user_id, device), padded)?;

    Ok(SealedName { nonce, ciphertext })
}

pub fn open_name(
    key: &SyncKey,
    user_id: &str,
    device: &str,
    sealed: &SealedName,
) -> Option<DeviceName> {
    let padded = decrypt(
        key,
        &associated_data(user_id, device),
        &sealed.nonce,
        &sealed.ciphertext,
    )
    .ok()?;
    let text = String::from_utf8(padded).ok()?;

    DeviceName::parse(text.trim_end_matches(char::from(PADDING))).ok()?
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Contents, Envelope, KdfParams, open, seal};

    const USER: &str = "100";
    const DEVICE: &str = "0123456789abcdef";

    fn cheap() -> KdfParams {
        KdfParams {
            memory_kib: 64,
            iterations: 1,
            ..KdfParams::fresh().unwrap()
        }
    }

    fn name(text: &str) -> DeviceName {
        DeviceName::parse(text).unwrap().unwrap()
    }

    #[test]
    fn a_name_opens_only_for_its_key_account_and_device() {
        let kdf = cheap();
        let key = kdf.derive("p").unwrap();
        let other = kdf.derive("q").unwrap();

        let sealed = seal_name(&key, USER, DEVICE, &name("Desk")).unwrap();
        let longer = seal_name(&key, USER, DEVICE, &name("The laptop upstairs")).unwrap();

        assert_eq!(open_name(&key, USER, DEVICE, &sealed), Some(name("Desk")));
        assert_eq!(open_name(&other, USER, DEVICE, &sealed), None);
        assert_eq!(open_name(&key, "200", DEVICE, &sealed), None);
        assert_eq!(open_name(&key, USER, "fedcba9876543210", &sealed), None);
        assert_eq!(sealed.ciphertext.len(), longer.ciphertext.len());
        assert!(sealed.is_storable());
    }

    #[test]
    fn a_name_never_opens_as_settings_nor_settings_as_a_name() {
        let kdf = cheap();
        let key = kdf.derive("p").unwrap();

        let sealed = seal_name(&key, USER, DEVICE, &name("Desk")).unwrap();
        let settings = seal(&key, &kdf, USER, &Contents::default()).unwrap();

        let disguised = Envelope {
            nonce: sealed.nonce,
            ciphertext: sealed.ciphertext,
            ..settings.clone()
        };
        let renamed = SealedName {
            nonce: settings.nonce,
            ciphertext: settings.ciphertext,
        };

        assert!(open(&key, USER, &disguised).is_err());
        assert_eq!(open_name(&key, USER, DEVICE, &renamed), None);
        assert_eq!(open_name(&key, USER, &kdf.salt, &renamed), None);
    }

    #[test]
    fn names_are_trimmed_optional_and_bounded() {
        assert_eq!(DeviceName::parse("  \n"), Ok(None));
        assert_eq!(name(" Desk \n").as_str(), "Desk");
        assert_eq!(
            DeviceName::parse(&"x".repeat(NAME_BYTES + 1)),
            Err(DeviceNameError::TooLong {
                found: NAME_BYTES + 1
            })
        );
        assert_eq!(
            DeviceName::parse("a\u{1b}[2Jb"),
            Err(DeviceNameError::ControlCharacter)
        );
    }

    #[test]
    fn oversized_or_malformed_sealed_names_are_not_storable() {
        let oversized = SealedName {
            nonce: String::new(),
            ciphertext: "A".repeat(LONGEST_SEALED_FIELD + 4),
        };
        let malformed = SealedName {
            nonce: "not base64!".to_owned(),
            ciphertext: String::new(),
        };

        assert!(!oversized.is_storable());
        assert!(!malformed.is_storable());
    }

    #[test]
    fn device_ids_are_fresh_and_recognised() {
        let first = random_device_id().unwrap();
        let second = random_device_id().unwrap();

        assert_ne!(first, second);
        assert!(is_device_id(&first));
        assert!(!is_device_id(""));
        assert!(!is_device_id("../../v1/account"));
        assert!(!is_device_id("0123456789ABCDEF"));
    }
}
