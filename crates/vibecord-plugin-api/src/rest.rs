use http::Method;
use serde_json::Value;

use crate::RawBody;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RequestHead {
    pub method: Method,
    pub host: String,
    pub path: String,
    pub query: Option<String>,
}

impl RequestHead {
    pub fn api_route(&self) -> Option<&str> {
        let rest = self.path.strip_prefix("/api")?;

        let Some(versioned) = rest.strip_prefix("/v") else {
            return Some(rest).filter(|route| route.starts_with('/') || route.is_empty());
        };

        let digits = versioned.bytes().take_while(u8::is_ascii_digit).count();
        let route = &versioned[digits..];

        (digits > 0 && (route.starts_with('/') || route.is_empty())).then_some(route)
    }

    pub fn route_segments(&self) -> Option<Vec<&str>> {
        self.api_route().map(|route| {
            route
                .split('/')
                .filter(|segment| !segment.is_empty())
                .collect()
        })
    }

    pub fn matches(&self, method: &Method, pattern: &[&str]) -> bool {
        if self.method != method {
            return false;
        }

        self.route_segments().is_some_and(|segments| {
            segments.len() == pattern.len()
                && segments
                    .iter()
                    .zip(pattern)
                    .all(|(segment, expected)| *expected == "*" || segment == expected)
        })
    }

    pub fn query_value(&self, name: &str) -> Option<String> {
        self.query
            .as_deref()?
            .split('&')
            .filter_map(|pair| pair.split_once('=').or(Some((pair, ""))))
            .find(|(key, _)| percent_decode(key) == name)
            .map(|(_, value)| percent_decode(value))
    }

    pub fn host_is_or_under(&self, domain: &str) -> bool {
        self.host == domain
            || self
                .host
                .strip_suffix(domain)
                .is_some_and(|prefix| prefix.ends_with('.'))
    }
}

fn hex_value(byte: u8) -> Option<u8> {
    char::from(byte)
        .to_digit(16)
        .and_then(|digit| u8::try_from(digit).ok())
}

fn escaped_byte(bytes: &[u8], percent: usize) -> Option<u8> {
    if bytes[percent] != b'%' {
        return None;
    }

    let high = hex_value(*bytes.get(percent + 1)?)?;
    let low = hex_value(*bytes.get(percent + 2)?)?;

    Some(high << 4 | low)
}

pub fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;

    while index < bytes.len() {
        match escaped_byte(bytes, index) {
            Some(byte) => {
                decoded.push(byte);
                index += 3;
            }

            None => {
                decoded.push(if bytes[index] == b'+' {
                    b' '
                } else {
                    bytes[index]
                });
                index += 1;
            }
        }
    }

    String::from_utf8_lossy(&decoded).into_owned()
}

#[derive(Clone, Debug, PartialEq)]
pub struct RestRequest {
    pub head: RequestHead,
    pub body: Option<Value>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct RestResponse {
    pub status: u16,
    pub body: Option<Value>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SyntheticResponse {
    pub status: u16,
    pub body: Option<Value>,
    pub raw: Option<RawBody>,
}

impl SyntheticResponse {
    pub fn no_content() -> Self {
        Self {
            status: 204,
            body: None,
            raw: None,
        }
    }

    pub fn json(status: u16, body: Value) -> Self {
        Self {
            status,
            body: Some(body),
            raw: None,
        }
    }

    pub fn bytes(status: u16, content_type: impl Into<String>, data: Vec<u8>) -> Self {
        Self {
            status,
            body: None,
            raw: Some(RawBody {
                content_type: content_type.into(),
                data,
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn head(method: Method, path: &str) -> RequestHead {
        RequestHead {
            method,
            host: "discord.com".into(),
            path: path.into(),
            query: None,
        }
    }

    #[test]
    fn strips_api_version_prefix() {
        assert_eq!(
            head(Method::GET, "/api/v9/users/@me").api_route(),
            Some("/users/@me")
        );
        assert_eq!(
            head(Method::GET, "/api/v10/gateway").api_route(),
            Some("/gateway")
        );
        assert_eq!(
            head(Method::GET, "/api/users/@me").api_route(),
            Some("/users/@me")
        );
        assert_eq!(head(Method::GET, "/api/vx/users").api_route(), None);
        assert_eq!(head(Method::GET, "/apix/users").api_route(), None);
        assert_eq!(head(Method::GET, "/assets/app.js").api_route(), None);
    }

    #[test]
    fn query_values_are_found_by_name_and_decoded() {
        let mut search = head(Method::GET, "/api/v9/gifs/search");

        search.query = Some("q=cute+cats%21&media_format=tinywebp&empty&bad=%zz%2".into());

        assert_eq!(search.query_value("q").as_deref(), Some("cute cats!"));
        assert_eq!(
            search.query_value("media_format").as_deref(),
            Some("tinywebp")
        );
        assert_eq!(search.query_value("empty").as_deref(), Some(""));
        assert_eq!(search.query_value("bad").as_deref(), Some("%zz%2"));
        assert_eq!(search.query_value("locale"), None);
        assert_eq!(head(Method::GET, "/").query_value("q"), None);
    }

    #[test]
    fn matches_route_patterns_with_wildcards() {
        let typing = head(Method::POST, "/api/v9/channels/123/typing");

        assert!(typing.matches(&Method::POST, &["channels", "*", "typing"]));
        assert!(!typing.matches(&Method::GET, &["channels", "*", "typing"]));
        assert!(!typing.matches(&Method::POST, &["channels", "*", "messages"]));
        assert!(!typing.matches(&Method::POST, &["channels", "*"]));
    }

    #[test]
    fn host_suffix_matching_respects_label_boundaries() {
        let mut request = head(Method::POST, "/api/1/envelope/");

        request.host = "o64374.ingest.us.sentry.io".into();

        assert!(request.host_is_or_under("sentry.io"));
        assert!(!request.host_is_or_under("ry.io"));

        request.host = "notsentry.io".into();

        assert!(!request.host_is_or_under("sentry.io"));
    }
}
