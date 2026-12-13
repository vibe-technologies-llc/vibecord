use serde::{Deserialize, Serialize};

use crate::Envelope;

pub const LOGIN_ROUTE: &str = "/v1/login";
pub const CALLBACK_ROUTE: &str = "/v1/oauth/callback";
pub const TOKEN_ROUTE: &str = "/v1/token";
pub const SETTINGS_ROUTE: &str = "/v1/settings";
pub const ACCOUNT_ROUTE: &str = "/v1/account";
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
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub struct Stored {
    pub revision: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub envelope: Option<Envelope>,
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
