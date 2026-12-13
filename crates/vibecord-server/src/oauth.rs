use http::Method;
use serde::Deserialize;
use vibecord_sync::{HttpError, HttpsClient, Outgoing, form_encode};

use crate::config::ServerConfig;

#[derive(Debug, thiserror::Error)]
pub enum OAuthError {
    #[error("reaching Discord failed")]
    Http(#[from] HttpError),
    #[error("Discord refused the {step} with HTTP {status}")]
    Refused { step: &'static str, status: u16 },
    #[error("Discord's answer to the {step} could not be read")]
    Unreadable { step: &'static str },
    #[error("Discord named a user id that is not a snowflake")]
    InvalidUser,
}

#[derive(Deserialize)]
struct TokenAnswer {
    access_token: String,
}

#[derive(Deserialize)]
struct User {
    id: String,
}

pub struct Discord {
    client: HttpsClient,
    client_id: String,
    secret: String,
    api: String,
    authorize: String,
    redirect: String,
}

impl Discord {
    pub fn new(client: HttpsClient, config: &ServerConfig, secret: String) -> Self {
        Self {
            client,
            client_id: config.discord.client_id.clone(),
            secret,
            api: config.discord.api.trim_end_matches('/').to_owned(),
            authorize: config.discord.authorize_url.clone(),
            redirect: config.callback_url(),
        }
    }

    pub fn authorize_url(&self, state: &str) -> String {
        format!(
            "{}?response_type=code&client_id={}&scope=identify&prompt=consent&redirect_uri={}&state={}",
            self.authorize,
            form_encode(&self.client_id),
            form_encode(&self.redirect),
            form_encode(state)
        )
    }

    pub async fn user_of(&self, code: &str) -> Result<String, OAuthError> {
        let exchanged = self
            .client
            .send(
                Outgoing::new(Method::POST, format!("{}/oauth2/token", self.api)).form(&[
                    ("grant_type", "authorization_code"),
                    ("code", code),
                    ("redirect_uri", &self.redirect),
                    ("client_id", &self.client_id),
                    ("client_secret", &self.secret),
                ]),
            )
            .await?;

        if !exchanged.is_success() {
            return Err(OAuthError::Refused {
                step: "code exchange",
                status: exchanged.status,
            });
        }

        let token = exchanged
            .json::<TokenAnswer>()
            .ok_or(OAuthError::Unreadable {
                step: "code exchange",
            })?
            .access_token;

        let user = self
            .client
            .send(Outgoing::new(Method::GET, format!("{}/users/@me", self.api)).bearer(&token))
            .await;

        self.revoke(&token).await;

        let user = user?;

        if !user.is_success() {
            return Err(OAuthError::Refused {
                step: "user lookup",
                status: user.status,
            });
        }

        let id = user
            .json::<User>()
            .ok_or(OAuthError::Unreadable {
                step: "user lookup",
            })?
            .id;

        if id.is_empty() || !id.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err(OAuthError::InvalidUser);
        }

        Ok(id)
    }

    async fn revoke(&self, token: &str) {
        let revoked = self
            .client
            .send(
                Outgoing::new(Method::POST, format!("{}/oauth2/token/revoke", self.api)).form(&[
                    ("token", token),
                    ("token_type_hint", "access_token"),
                    ("client_id", &self.client_id),
                    ("client_secret", &self.secret),
                ]),
            )
            .await;

        if let Err(error) = revoked {
            tracing::debug!(%error, "revoking the Discord access token failed");
        }
    }
}
