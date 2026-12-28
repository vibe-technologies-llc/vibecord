use base64::{Engine, engine::general_purpose::STANDARD};
use http::Method;
use serde_json::Value;
use vibecord_plugin_api::{
    FetchResponse, PluginSettings, Timestamp, Upload, UploadFraming, UploadTarget, is_loopback_http,
};

use super::{
    ACCESS_KEY, ADDRESS, BUCKET, NEST, PASSWORD, PUBLIC_URL, REGION, S3, SECRET_KEY, SERVICE,
    TOKEN, USERNAME, WEBDAV, ZIPLINE,
    sigv4::{self, Canonical, Keys},
};
use crate::links;

const NEST_ADDRESS: &str = "https://nest.rip";
const NEST_ROUTE: &str = "/api/files/upload";
const ZIPLINE_ROUTE: &str = "/api/upload";
const FILE_FIELD: &str = "file";
const MAX_LINK_BYTES: usize = 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Address {
    origin: String,
    authority: String,
    path: String,
}

impl Address {
    pub fn parse(written: &str) -> Option<Self> {
        let written = written.trim();
        let (scheme, rest) = written.split_once("://")?;
        let end = rest.find('/').unwrap_or(rest.len());

        let authority = rest[..end].to_ascii_lowercase();
        let host = authority
            .rsplit_once(':')
            .filter(|(_, port)| !port.contains(']'));

        let allowed = scheme == "https" || is_loopback_http(written);
        let port_is_valid = host.is_none_or(|(name, port)| {
            !name.is_empty() && port.parse::<u16>().is_ok_and(|port| port != 0)
        });
        let host_is_valid = !authority.is_empty()
            && authority
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b".-:[]".contains(&byte));

        if !allowed || !port_is_valid || !host_is_valid || rest.contains(['?', '#']) {
            return None;
        }

        let path = rest[end..]
            .trim_end_matches('/')
            .bytes()
            .map(|byte| match byte {
                b'!'..=b'~' => char::from(byte).to_string(),
                _ => format!("%{byte:02X}"),
            })
            .collect();

        Some(Self {
            origin: format!("{scheme}://{authority}"),
            authority,
            path,
        })
    }

    fn at(&self, tail: &str) -> String {
        format!("{}{}{tail}", self.origin, self.path)
    }

    fn target(&self, tail: &str) -> UploadTarget {
        let url = self.at(tail);

        if is_loopback_http(&url) {
            UploadTarget::Loopback { url }
        } else {
            UploadTarget::Server { url }
        }
    }

    fn signs_as_written(&self) -> bool {
        self.path
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"/-_.~".contains(&byte))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Service {
    Zipline {
        address: Address,
        token: String,
    },
    Nest {
        address: Address,
        token: String,
    },
    S3 {
        address: Address,
        region: String,
        bucket: String,
        access: String,
        secret: String,
        public: Address,
    },
    WebDav {
        address: Address,
        authorization: Option<String>,
        public: Address,
    },
}

fn is_bucket(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('.')
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b".-_".contains(&byte))
}

fn json_link(service: &Service, body: &Value) -> Option<String> {
    let link = match service {
        Service::Zipline { .. } => {
            let file = body.get("files")?.get(0)?;

            file.get("url").unwrap_or(file).as_str()?
        }

        _ => body.get("fileURL")?.as_str()?,
    };
    let is_plain = link.len() <= MAX_LINK_BYTES
        && links::host_of(link).is_some_and(|host| !host.is_empty())
        && link
            .bytes()
            .all(|byte| byte.is_ascii_graphic() && !b"<>|".contains(&byte));

    is_plain.then(|| link.to_owned())
}

impl Service {
    pub fn read(settings: &PluginSettings) -> Option<Self> {
        let filled = |key| {
            Some(settings.text(key).trim())
                .filter(|text| !text.is_empty())
                .map(str::to_owned)
        };
        let address = || Address::parse(settings.text(ADDRESS));
        let public = || Address::parse(settings.text(PUBLIC_URL));

        match settings.text(SERVICE) {
            ZIPLINE => Some(Self::Zipline {
                address: address()?,
                token: filled(TOKEN)?,
            }),

            NEST => Some(Self::Nest {
                address: Address::parse(NEST_ADDRESS)?,
                token: filled(TOKEN)?,
            }),

            S3 => Some(Self::S3 {
                address: address().filter(Address::signs_as_written)?,
                region: settings.address(REGION).to_owned(),
                bucket: filled(BUCKET).filter(|bucket| is_bucket(bucket))?,
                access: filled(ACCESS_KEY)?,
                secret: filled(SECRET_KEY)?,
                public: public()?,
            }),

            WEBDAV => {
                let username = settings.text(USERNAME).trim();
                let password = settings.text(PASSWORD);

                let has_login = !username.is_empty() || !password.is_empty();

                Some(Self::WebDav {
                    address: address()?,
                    authorization: has_login.then(|| {
                        format!(
                            "Basic {}",
                            STANDARD.encode(format!("{username}:{password}"))
                        )
                    }),
                    public: public()?,
                })
            }

            _ => None,
        }
    }

    pub fn host(&self) -> &str {
        match self {
            Self::Zipline { address, .. }
            | Self::Nest { address, .. }
            | Self::S3 { address, .. }
            | Self::WebDav { address, .. } => &address.authority,
        }
    }

    pub fn upload(&self, stored: &str, content_type: &str, now: Timestamp) -> Option<Upload> {
        let as_form = |address: &Address, route, token: &String| Upload {
            method: Method::POST,
            target: address.target(route),
            headers: vec![("Authorization".to_owned(), token.clone())],
            framing: UploadFraming::FilePart {
                field: FILE_FIELD,
                filename: stored.to_owned(),
                content_type: content_type.to_owned(),
            },
        };
        let as_object = |target, headers| Upload {
            method: Method::PUT,
            target,
            headers,
            framing: UploadFraming::Raw {
                content_type: content_type.to_owned(),
            },
        };

        match self {
            Self::Zipline { address, token } => Some(as_form(address, ZIPLINE_ROUTE, token)),
            Self::Nest { address, token } => Some(as_form(address, NEST_ROUTE, token)),

            Self::S3 {
                address,
                region,
                bucket,
                access,
                secret,
                ..
            } => {
                let object = format!("/{bucket}/{stored}");
                let date = sigv4::amz_date(now)?;
                let keys = Keys {
                    access,
                    secret,
                    region,
                };

                let authorization = sigv4::authorization(
                    &keys,
                    &date,
                    &Canonical {
                        method: Method::PUT.as_str(),
                        path: &format!("{}{object}", address.path),
                        query: "",
                        headers: &[
                            ("content-type", content_type),
                            ("host", &address.authority),
                            ("x-amz-content-sha256", sigv4::UNSIGNED_PAYLOAD),
                            ("x-amz-date", &date),
                        ],
                        payload: sigv4::UNSIGNED_PAYLOAD,
                    },
                );

                Some(as_object(
                    address.target(&object),
                    vec![
                        ("Authorization".to_owned(), authorization),
                        (
                            "x-amz-content-sha256".to_owned(),
                            sigv4::UNSIGNED_PAYLOAD.to_owned(),
                        ),
                        ("x-amz-date".to_owned(), date),
                    ],
                ))
            }

            Self::WebDav {
                address,
                authorization,
                ..
            } => Some(as_object(
                address.target(&format!("/{stored}")),
                authorization
                    .iter()
                    .map(|login| ("Authorization".to_owned(), login.clone()))
                    .collect(),
            )),
        }
    }

    pub fn link(&self, stored: &str, answer: &FetchResponse) -> Option<String> {
        match self {
            Self::Zipline { .. } | Self::Nest { .. } => json_link(self, &answer.json()?),

            Self::S3 { public, .. } | Self::WebDav { public, .. } => {
                Some(public.at(&format!("/{stored}")))
            }
        }
    }
}
