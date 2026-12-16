use std::{fmt, str::FromStr};

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum HostPatternError {
    #[error("host pattern is empty")]
    Empty,
    #[error("host pattern `{0}` has more than one `*`")]
    MultipleWildcards(String),
    #[error("host pattern `{0}` may only use `*` in its first label")]
    WildcardOutsideFirstLabel(String),
    #[error("host pattern `{0}` needs at least two labels after the wildcard")]
    WildcardTooBroad(String),
    #[error("host pattern `{0}` contains characters that cannot appear in a host name")]
    InvalidCharacters(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Shape {
    Exact,
    AnySubdomain {
        domain: String,
    },
    LabelGlob {
        prefix: String,
        suffix: String,
        domain: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostPattern {
    raw: String,
    shape: Shape,
}

impl HostPattern {
    pub fn as_str(&self) -> &str {
        &self.raw
    }

    pub fn domain(&self) -> &str {
        match &self.shape {
            Shape::Exact => &self.raw,
            Shape::AnySubdomain { domain } | Shape::LabelGlob { domain, .. } => domain,
        }
    }

    pub fn matches(&self, host: &str) -> bool {
        let host = host.strip_suffix('.').unwrap_or(host);

        match &self.shape {
            Shape::Exact => host.eq_ignore_ascii_case(&self.raw),

            Shape::AnySubdomain { domain } => {
                host.len() > domain.len() + 1
                    && host[host.len() - domain.len()..].eq_ignore_ascii_case(domain)
                    && host.as_bytes()[host.len() - domain.len() - 1] == b'.'
            }

            Shape::LabelGlob {
                prefix,
                suffix,
                domain,
            } => {
                let Some((label, rest)) = host.split_once('.') else {
                    return false;
                };

                rest.eq_ignore_ascii_case(domain)
                    && label.len() >= prefix.len() + suffix.len()
                    && label[..prefix.len()].eq_ignore_ascii_case(prefix)
                    && label[label.len() - suffix.len()..].eq_ignore_ascii_case(suffix)
            }
        }
    }

    fn validate_characters(raw: &str) -> Result<(), HostPatternError> {
        let valid = raw
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'*'))
            && !raw.starts_with('.')
            && !raw.ends_with('.')
            && !raw.contains("..");

        valid
            .then_some(())
            .ok_or_else(|| HostPatternError::InvalidCharacters(raw.to_owned()))
    }
}

impl FromStr for HostPattern {
    type Err = HostPatternError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let raw = text.trim().to_ascii_lowercase();

        if raw.is_empty() {
            return Err(HostPatternError::Empty);
        }

        Self::validate_characters(&raw)?;

        let shape = match raw.matches('*').count() {
            0 => Shape::Exact,

            1 => {
                let (label, domain) = raw
                    .split_once('.')
                    .ok_or_else(|| HostPatternError::WildcardTooBroad(raw.clone()))?;

                if !label.contains('*') {
                    return Err(HostPatternError::WildcardOutsideFirstLabel(raw));
                }

                if !domain.contains('.') {
                    return Err(HostPatternError::WildcardTooBroad(raw));
                }

                let (prefix, suffix) = label.split_once('*').unwrap_or_default();

                if prefix.is_empty() && suffix.is_empty() {
                    Shape::AnySubdomain {
                        domain: domain.to_owned(),
                    }
                } else {
                    Shape::LabelGlob {
                        prefix: prefix.to_owned(),
                        suffix: suffix.to_owned(),
                        domain: domain.to_owned(),
                    }
                }
            }

            _ => return Err(HostPatternError::MultipleWildcards(raw)),
        };

        Ok(Self { raw, shape })
    }
}

impl fmt::Display for HostPattern {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.raw)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pattern(text: &str) -> HostPattern {
        text.parse().unwrap()
    }

    #[test]
    fn exact_patterns_ignore_case_and_trailing_dot() {
        let discord = pattern("discord.com");

        assert!(discord.matches("discord.com"));
        assert!(discord.matches("Discord.COM."));
        assert!(!discord.matches("cdn.discord.com"));
        assert_eq!(discord.domain(), "discord.com");
    }

    #[test]
    fn leading_wildcard_matches_any_subdomain_depth() {
        let sentry = pattern("*.sentry.io");

        assert!(sentry.matches("o64374.ingest.us.sentry.io"));
        assert!(!sentry.matches("sentry.io"));
        assert!(!sentry.matches("notsentry.io"));
        assert_eq!(sentry.domain(), "sentry.io");
    }

    #[test]
    fn label_glob_matches_one_label() {
        let gateway = pattern("gateway-*.discord.gg");

        assert!(gateway.matches("gateway-us-east1-c.discord.gg"));
        assert!(!gateway.matches("gateway.discord.gg"));
        assert!(!gateway.matches("x.gateway-us.discord.gg"));
        assert!(!gateway.matches("remote-auth-gateway.discord.gg"));
        assert_eq!(gateway.domain(), "discord.gg");
    }

    #[test]
    fn rejects_unsafe_patterns() {
        assert_eq!("".parse::<HostPattern>(), Err(HostPatternError::Empty));
        assert_eq!(
            "*.gg".parse::<HostPattern>(),
            Err(HostPatternError::WildcardTooBroad("*.gg".into()))
        );
        assert_eq!(
            "*".parse::<HostPattern>(),
            Err(HostPatternError::WildcardTooBroad("*".into()))
        );
        assert_eq!(
            "a.*.discord.gg".parse::<HostPattern>(),
            Err(HostPatternError::WildcardOutsideFirstLabel(
                "a.*.discord.gg".into()
            ))
        );
        assert_eq!(
            "*.*.discord.gg".parse::<HostPattern>(),
            Err(HostPatternError::MultipleWildcards("*.*.discord.gg".into()))
        );
        assert_eq!(
            "disc ord.com".parse::<HostPattern>(),
            Err(HostPatternError::InvalidCharacters("disc ord.com".into()))
        );
    }
}
