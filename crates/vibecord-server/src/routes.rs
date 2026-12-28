use std::{collections::HashMap, convert::Infallible, sync::Arc, time::Instant};

use bytes::Bytes;
use http::{HeaderValue, Method, Request, Response, StatusCode, header};
use http_body_util::{BodyExt, Full, Limited};
use hyper::body::Incoming;
use serde::Serialize;
use tracing::{info, warn};
use vibecord_sync::{
    ACCOUNT_ROUTE, CALLBACK_ROUTE, Conflict, DEVICES_ROUTE, DeviceList, ErrorBody, LOGIN_ROUTE,
    LOOPBACK_CALLBACK_PATH, NAME_SEGMENT, NameRequest, OWN_DEVICE, SETTINGS_ROUTE, StoreRequest,
    Stored, TOKEN_ROUTE, TokenAnswer, TokenRequest, UNKNOWN_DEVICE, form_encode, is_device_id,
    random_token,
};

use crate::{
    config::ServerConfig,
    logins::Logins,
    oauth::Discord,
    store::{Revocation, Saved, SignedIn, Store},
};

const BODY_LIMIT: usize = 1024 * 1024;
const NAME_BODY_LIMIT: usize = 4 * 1024;
const BEARER: &str = "Bearer ";

pub struct App {
    pub config: ServerConfig,
    pub store: Store,
    pub logins: Logins,
    pub discord: Discord,
}

type Answer = Response<Full<Bytes>>;

struct Signed {
    token: String,
    account: SignedIn,
}

enum DeviceTarget<'a> {
    Device(&'a str),
    Name(&'a str),
}

fn device_target(path: &str) -> Option<DeviceTarget<'_>> {
    let rest = path.strip_prefix(DEVICES_ROUTE)?.strip_prefix('/')?;

    match rest.split_once('/') {
        None => Some(DeviceTarget::Device(rest)),
        Some((device, NAME_SEGMENT)) => Some(DeviceTarget::Name(device)),
        Some(_) => None,
    }
}

fn respond(status: StatusCode, content_type: &'static str, body: impl Into<Bytes>) -> Answer {
    let mut response = Response::new(Full::new(body.into()));

    *response.status_mut() = status;
    response
        .headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response.headers_mut().insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    response
}

fn json(status: StatusCode, body: &impl Serialize) -> Answer {
    respond(
        status,
        "application/json",
        serde_json::to_vec(body).unwrap_or_default(),
    )
}

fn error(status: StatusCode, code: &str) -> Answer {
    json(
        status,
        &ErrorBody {
            error: code.to_owned(),
        },
    )
}

fn page(status: StatusCode, text: &str) -> Answer {
    respond(status, "text/plain; charset=utf-8", text.to_owned())
}

fn redirect(location: &str) -> Answer {
    let mut response = respond(StatusCode::FOUND, "text/plain; charset=utf-8", "");

    if let Ok(location) = HeaderValue::from_str(location) {
        response.headers_mut().insert(header::LOCATION, location);
    }

    response
}

fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;

    while index < bytes.len() {
        let hex = bytes
            .get(index + 1..index + 3)
            .and_then(|pair| std::str::from_utf8(pair).ok())
            .and_then(|pair| u8::from_str_radix(pair, 16).ok());

        match (bytes[index], hex) {
            (b'%', Some(byte)) => {
                decoded.push(byte);
                index += 3;
            }

            (b'+', _) => {
                decoded.push(b' ');
                index += 1;
            }

            (byte, _) => {
                decoded.push(byte);
                index += 1;
            }
        }
    }

    String::from_utf8_lossy(&decoded).into_owned()
}

fn query(request: &Request<Incoming>) -> HashMap<String, String> {
    request
        .uri()
        .query()
        .unwrap_or_default()
        .split('&')
        .filter_map(|pair| pair.split_once('='))
        .map(|(name, value)| (percent_decode(name), percent_decode(value)))
        .collect()
}

fn bearer(request: &Request<Incoming>) -> Option<String> {
    request
        .headers()
        .get(header::AUTHORIZATION)?
        .to_str()
        .ok()?
        .strip_prefix(BEARER)
        .map(str::to_owned)
}

async fn body<T: serde::de::DeserializeOwned>(
    request: Request<Incoming>,
    limit: usize,
) -> Option<T> {
    let bytes = Limited::new(request.into_body(), limit)
        .collect()
        .await
        .ok()?
        .to_bytes();

    serde_json::from_slice(&bytes).ok()
}

impl App {
    pub async fn handle(self: Arc<Self>, request: Request<Incoming>) -> Result<Answer, Infallible> {
        let method = request.method().clone();
        let path = request.uri().path().to_owned();

        let answer = match (method, path.as_str()) {
            (Method::GET, LOGIN_ROUTE) => self.login(&request),
            (Method::GET, CALLBACK_ROUTE) => self.callback(&request).await,
            (Method::POST, TOKEN_ROUTE) => self.token(request).await,
            (Method::DELETE, TOKEN_ROUTE) => match self.authorise(&request) {
                Ok(signed) => self.sign_out(&signed),
                Err(refused) => refused,
            },
            (Method::GET, SETTINGS_ROUTE) => match self.authorise(&request) {
                Ok(signed) => self.read(&signed),
                Err(refused) => refused,
            },
            (Method::PUT, SETTINGS_ROUTE) => match self.authorise(&request) {
                Ok(signed) => self.write(request, &signed).await,
                Err(refused) => refused,
            },
            (Method::DELETE, ACCOUNT_ROUTE) => match self.authorise(&request) {
                Ok(signed) => self.forget(&signed),
                Err(refused) => refused,
            },
            (Method::GET, DEVICES_ROUTE) => match self.authorise(&request) {
                Ok(signed) => self.devices(&signed),
                Err(refused) => refused,
            },
            (method, path) => match (method, device_target(path)) {
                (Method::DELETE, Some(DeviceTarget::Device(device))) => {
                    match self.authorise(&request) {
                        Ok(signed) => self.revoke_device(&signed, device),
                        Err(refused) => refused,
                    }
                }

                (Method::PUT, Some(DeviceTarget::Name(device))) => match self.authorise(&request) {
                    Ok(signed) => self.name_device(request, &signed, device).await,
                    Err(refused) => refused,
                },

                _ => error(StatusCode::NOT_FOUND, "not_found"),
            },
        };

        Ok(answer)
    }

    fn login(&self, request: &Request<Incoming>) -> Answer {
        let query = query(request);
        let field = |name: &str| query.get(name).map(String::as_str).unwrap_or_default();

        match self.logins.start(
            field("port"),
            field("state"),
            field("challenge"),
            Instant::now(),
        ) {
            Ok(key) => redirect(&self.discord.authorize_url(&key)),
            Err(refusal) => page(StatusCode::BAD_REQUEST, &refusal.to_string()),
        }
    }

    async fn callback(&self, request: &Request<Incoming>) -> Answer {
        let query = query(request);
        let now = Instant::now();

        let Some(login) = query
            .get("state")
            .and_then(|key| self.logins.resume(key, now))
        else {
            return page(
                StatusCode::BAD_REQUEST,
                "This login is unknown or expired. Run `vibecord sync login` again.",
            );
        };

        let Some(code) = query.get("code") else {
            return page(
                StatusCode::FORBIDDEN,
                "Discord did not authorise the login. Run `vibecord sync login` again to retry.",
            );
        };

        let user_id = match self.discord.user_of(code).await {
            Ok(user_id) => user_id,

            Err(failure) => {
                warn!(error = %failure, "a Discord login failed");
                return page(
                    StatusCode::BAD_GATEWAY,
                    "Discord could not confirm the account. Run `vibecord sync login` again.",
                );
            }
        };

        if !self.config.allows(&user_id) {
            info!("a Discord account outside allowed_users tried to sign in");
            return page(
                StatusCode::FORBIDDEN,
                "This Discord account may not use this server. Its owner can add it to allowed_users.",
            );
        }

        match self.logins.issue(&login, &user_id, now) {
            Ok(issued) => redirect(&format!(
                "http://127.0.0.1:{}{LOOPBACK_CALLBACK_PATH}?code={}&state={}",
                login.port,
                form_encode(&issued),
                form_encode(&login.state)
            )),
            Err(refusal) => page(StatusCode::SERVICE_UNAVAILABLE, &refusal.to_string()),
        }
    }

    async fn token(&self, request: Request<Incoming>) -> Answer {
        let Some(asked) = body::<TokenRequest>(request, BODY_LIMIT).await else {
            return error(StatusCode::BAD_REQUEST, "malformed_request");
        };

        let Some(user_id) = self
            .logins
            .redeem(&asked.code, &asked.verifier, Instant::now())
        else {
            return error(StatusCode::BAD_REQUEST, "invalid_code");
        };

        let token = match random_token() {
            Ok(token) => token,

            Err(failure) => {
                warn!(error = %failure, "issuing a token failed");
                return error(StatusCode::INTERNAL_SERVER_ERROR, "random_failed");
            }
        };

        let device = match self.store.add_token(&token, &user_id) {
            Ok(device) => device,

            Err(failure) => {
                warn!(error = %failure, "saving a token failed");
                return error(StatusCode::INTERNAL_SERVER_ERROR, "store_failed");
            }
        };

        info!("a device signed in");
        json(
            StatusCode::OK,
            &TokenAnswer {
                token,
                user_id,
                device: Some(device),
            },
        )
    }

    fn authorise(&self, request: &Request<Incoming>) -> Result<Signed, Answer> {
        let Some(token) = bearer(request) else {
            return Err(error(StatusCode::UNAUTHORIZED, "missing_token"));
        };

        self.recognise(token)
    }

    fn recognise(&self, token: String) -> Result<Signed, Answer> {
        match self.store.signed_in(&token) {
            Ok(Some(account)) if self.config.allows(&account.user_id) => {
                if let Err(failure) = self.store.mark_used(&token) {
                    warn!(error = %failure, "recording a device's use failed");
                }

                Ok(Signed { token, account })
            }

            Ok(_) => Err(error(StatusCode::UNAUTHORIZED, "invalid_token")),

            Err(failure) => {
                warn!(error = %failure, "reading the tokens failed");
                Err(error(StatusCode::INTERNAL_SERVER_ERROR, "store_failed"))
            }
        }
    }

    async fn signed_body<T: serde::de::DeserializeOwned>(
        &self,
        request: Request<Incoming>,
        signed: &Signed,
        limit: usize,
    ) -> Result<T, Answer> {
        let asked = body(request, limit)
            .await
            .ok_or_else(|| error(StatusCode::BAD_REQUEST, "malformed_request"))?;

        self.recognise(signed.token.clone())?;

        Ok(asked)
    }

    fn devices(&self, signed: &Signed) -> Answer {
        match self.store.devices(&signed.account) {
            Ok(devices) => json(StatusCode::OK, &DeviceList { devices }),

            Err(failure) => {
                warn!(error = %failure, "reading the devices failed");
                error(StatusCode::INTERNAL_SERVER_ERROR, "store_failed")
            }
        }
    }

    async fn name_device(
        &self,
        request: Request<Incoming>,
        signed: &Signed,
        device: &str,
    ) -> Answer {
        let asked = match self
            .signed_body::<NameRequest>(request, signed, NAME_BODY_LIMIT)
            .await
        {
            Ok(asked) => asked,
            Err(refused) => return refused,
        };

        if !asked.name.is_storable() {
            return error(StatusCode::BAD_REQUEST, "malformed_request");
        }

        if !is_device_id(device) {
            return error(StatusCode::NOT_FOUND, UNKNOWN_DEVICE);
        }

        match self
            .store
            .name_device(&signed.account.user_id, device, asked.name)
        {
            Ok(true) => respond(StatusCode::NO_CONTENT, "application/json", ""),
            Ok(false) => error(StatusCode::NOT_FOUND, UNKNOWN_DEVICE),

            Err(failure) => {
                warn!(error = %failure, "naming a device failed");
                error(StatusCode::INTERNAL_SERVER_ERROR, "store_failed")
            }
        }
    }

    fn revoke_device(&self, signed: &Signed, device: &str) -> Answer {
        if !is_device_id(device) {
            return error(StatusCode::NOT_FOUND, UNKNOWN_DEVICE);
        }

        match self.store.revoke_device(&signed.account, device) {
            Ok(Revocation::Revoked) => {
                info!("a device was signed out by another");
                respond(StatusCode::NO_CONTENT, "application/json", "")
            }

            Ok(Revocation::Unknown) => error(StatusCode::NOT_FOUND, UNKNOWN_DEVICE),
            Ok(Revocation::OwnDevice) => error(StatusCode::CONFLICT, OWN_DEVICE),

            Err(failure) => {
                warn!(error = %failure, "revoking a device failed");
                error(StatusCode::INTERNAL_SERVER_ERROR, "store_failed")
            }
        }
    }

    fn sign_out(&self, signed: &Signed) -> Answer {
        match self.store.revoke(&signed.token) {
            Ok(()) => respond(StatusCode::NO_CONTENT, "application/json", ""),

            Err(failure) => {
                warn!(error = %failure, "revoking a token failed");
                error(StatusCode::INTERNAL_SERVER_ERROR, "store_failed")
            }
        }
    }

    fn read(&self, signed: &Signed) -> Answer {
        match self.store.settings(&signed.account.user_id) {
            Ok(settings) => json(
                StatusCode::OK,
                &Stored {
                    revision: settings.revision,
                    envelope: settings.envelope,
                    device: Some(signed.account.device.clone()),
                },
            ),

            Err(failure) => {
                warn!(error = %failure, "reading settings failed");
                error(StatusCode::INTERNAL_SERVER_ERROR, "store_failed")
            }
        }
    }

    async fn write(&self, request: Request<Incoming>, signed: &Signed) -> Answer {
        let asked = match self
            .signed_body::<StoreRequest>(request, signed, BODY_LIMIT)
            .await
        {
            Ok(asked) => asked,
            Err(refused) => return refused,
        };

        match self
            .store
            .save_settings(&signed.account.user_id, asked.if_revision, asked.envelope)
        {
            Ok(Saved::Stored(revision)) => json(
                StatusCode::OK,
                &Stored {
                    revision,
                    envelope: None,
                    device: None,
                },
            ),
            Ok(Saved::Conflict(revision)) => json(StatusCode::CONFLICT, &Conflict { revision }),

            Err(failure) => {
                warn!(error = %failure, "saving settings failed");
                error(StatusCode::INTERNAL_SERVER_ERROR, "store_failed")
            }
        }
    }

    fn forget(&self, signed: &Signed) -> Answer {
        match self.store.forget_account(&signed.account.user_id) {
            Ok(()) => {
                info!("an account was forgotten");
                respond(StatusCode::NO_CONTENT, "application/json", "")
            }

            Err(failure) => {
                warn!(error = %failure, "forgetting an account failed");
                error(StatusCode::INTERNAL_SERVER_ERROR, "store_failed")
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_values_are_percent_decoded() {
        assert_eq!(percent_decode("a%20b+c%2Fd%zz"), "a b c/d%zz");
    }
}
