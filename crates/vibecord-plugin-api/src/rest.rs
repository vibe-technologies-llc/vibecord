use http::Method;
use serde_json::Value;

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

    pub fn host_is_or_under(&self, domain: &str) -> bool {
        self.host == domain
            || self
                .host
                .strip_suffix(domain)
                .is_some_and(|prefix| prefix.ends_with('.'))
    }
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
}

impl SyntheticResponse {
    pub fn no_content() -> Self {
        Self {
            status: 204,
            body: None,
        }
    }

    pub fn json(status: u16, body: Value) -> Self {
        Self {
            status,
            body: Some(body),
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
