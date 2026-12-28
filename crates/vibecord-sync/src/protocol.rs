use serde::{Deserialize, Serialize};

use crate::{Envelope, SealedName};

pub const LOGIN_ROUTE: &str = "/v1/login";
pub const CALLBACK_ROUTE: &str = "/v1/oauth/callback";
pub const TOKEN_ROUTE: &str = "/v1/token";
pub const SETTINGS_ROUTE: &str = "/v1/settings";
pub const ACCOUNT_ROUTE: &str = "/v1/account";
pub const DEVICES_ROUTE: &str = "/v1/devices";
pub const NAME_SEGMENT: &str = "name";
pub const UNKNOWN_DEVICE: &str = "unknown_device";
pub const OWN_DEVICE: &str = "own_device";
pub const LOOPBACK_CALLBACK_PATH: &str = "/callback";

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct TokenRequest {
    pub code: String,
    pub verifier: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct TokenAnswer {
    pub token: String,
    pub user_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct DeviceEntry {
    pub id: String,
    pub created_at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_used_day: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<SealedName>,
    #[serde(default)]
    pub current: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct DeviceList {
    pub devices: Vec<DeviceEntry>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct NameRequest {
    pub name: SealedName,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub struct Stored {
    pub revision: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub envelope: Option<Envelope>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub struct StoreRequest {
    pub if_revision: u64,
    pub envelope: Envelope,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct Conflict {
    pub revision: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct ErrorBody {
    pub error: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Deserialize)]
    struct StoredBeforeDevices {
        revision: u64,
    }

    #[derive(Deserialize)]
    struct TokenAnswerBeforeDevices {
        token: String,
    }

    #[test]
    fn answers_are_read_across_versions_with_and_without_device_ids() {
        let device = Some("0123456789abcdef".to_owned());
        let stored = Stored {
            revision: 3,
            envelope: None,
            device: device.clone(),
        };
        let signed = TokenAnswer {
            token: "t".into(),
            user_id: "1".into(),
            device,
        };

        let old_stored: StoredBeforeDevices =
            serde_json::from_str(&serde_json::to_string(&stored).unwrap()).unwrap();
        let old_signed: TokenAnswerBeforeDevices =
            serde_json::from_str(&serde_json::to_string(&signed).unwrap()).unwrap();
        let from_old_server: Stored = serde_json::from_str(r#"{"revision":3}"#).unwrap();
        let signed_by_old_server: TokenAnswer =
            serde_json::from_str(r#"{"token":"t","user_id":"1"}"#).unwrap();

        assert_eq!(old_stored.revision, 3);
        assert_eq!(old_signed.token, "t");
        assert_eq!(from_old_server.device, None);
        assert_eq!(signed_by_old_server.device, None);
    }
}
