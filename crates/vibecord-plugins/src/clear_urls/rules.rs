use std::collections::BTreeMap;

use regex::{Regex, RegexBuilder};
use serde::Deserialize;

pub const BUNDLED: &str = include_str!("clearurls-rules.json");

#[derive(Debug, thiserror::Error)]
pub enum RulesError {
    #[error("the ClearURLs rules are not the JSON document they should be")]
    Malformed(#[source] serde_json::Error),
    #[error("the ClearURLs rules hold no provider vibecord can use")]
    NoProviders,
}

#[derive(Deserialize)]
struct Document {
    providers: BTreeMap<String, ProviderData>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProviderData {
    url_pattern: String,
    #[serde(default)]
    complete_provider: bool,
    #[serde(default)]
    rules: Vec<String>,
    #[serde(default)]
    raw_rules: Vec<String>,
    #[serde(default)]
    exceptions: Vec<String>,
}

struct Provider {
    url: Regex,
    exceptions: Option<Regex>,
    params: Option<Regex>,
    raw: Option<Regex>,
}

pub struct RuleSet {
    providers: Vec<Provider>,
}

fn compiled(pattern: &str) -> Option<Regex> {
    RegexBuilder::new(pattern)
        .case_insensitive(true)
        .build()
        .ok()
}

fn alternation(patterns: &[String], wrap: impl Fn(&str) -> String) -> Option<Regex> {
    let usable: Vec<&String> = patterns
        .iter()
        .filter(|pattern| compiled(pattern).is_some())
        .collect();

    if usable.is_empty() {
        return None;
    }

    let joined = usable
        .iter()
        .map(|pattern| format!("(?:{pattern})"))
        .collect::<Vec<_>>()
        .join("|");

    compiled(&wrap(&joined))
}

fn whole_name(alternatives: &str) -> String {
    format!("^(?:{alternatives})$")
}

fn anywhere(alternatives: &str) -> String {
    alternatives.to_owned()
}

impl Provider {
    fn build(data: &ProviderData) -> Option<Self> {
        if data.complete_provider {
            return None;
        }

        let provider = Self {
            url: compiled(&data.url_pattern)?,
            exceptions: alternation(&data.exceptions, anywhere),
            params: alternation(&data.rules, whole_name),
            raw: alternation(&data.raw_rules, anywhere),
        };

        (provider.params.is_some() || provider.raw.is_some()).then_some(provider)
    }

    fn applies_to(&self, url: &str) -> bool {
        self.url.is_match(url)
            && !self
                .exceptions
                .as_ref()
                .is_some_and(|exceptions| exceptions.is_match(url))
    }

    fn clean(&self, url: &str) -> String {
        let without_params = match &self.params {
            Some(params) => strip_params(url, |name| params.is_match(name)),
            None => url.to_owned(),
        };

        match &self.raw {
            Some(raw) => raw.replace_all(&without_params, "").into_owned(),
            None => without_params,
        }
    }
}

impl RuleSet {
    pub fn parse(json: &str) -> Result<Self, RulesError> {
        let document: Document = serde_json::from_str(json).map_err(RulesError::Malformed)?;

        let providers: Vec<Provider> = document
            .providers
            .values()
            .filter_map(Provider::build)
            .collect();

        if providers.is_empty() {
            return Err(RulesError::NoProviders);
        }

        Ok(Self { providers })
    }

    pub fn bundled() -> Self {
        Self::parse(BUNDLED).unwrap_or(Self {
            providers: Vec::new(),
        })
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.providers.len()
    }

    pub fn clean(&self, url: &str) -> String {
        self.providers
            .iter()
            .fold(url.to_owned(), |current, provider| {
                if provider.applies_to(&current) {
                    provider.clean(&current)
                } else {
                    current
                }
            })
    }
}

pub fn strip_params(url: &str, tracking: impl Fn(&str) -> bool) -> String {
    let (without_fragment, fragment) = match url.split_once('#') {
        Some((before, after)) => (before, Some(after)),
        None => (url, None),
    };

    let Some((base, query)) = without_fragment.split_once('?') else {
        return url.to_owned();
    };

    let kept: Vec<&str> = query
        .split('&')
        .filter(|pair| !pair.is_empty())
        .filter(|pair| !tracking(pair.split('=').next().unwrap_or_default()))
        .collect();

    let mut cleaned = base.to_owned();

    if !kept.is_empty() {
        cleaned.push('?');
        cleaned.push_str(&kept.join("&"));
    }

    if let Some(fragment) = fragment {
        cleaned.push('#');
        cleaned.push_str(fragment);
    }

    cleaned
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_bundled_pattern_compiles() {
        let document: Document = serde_json::from_str(BUNDLED).unwrap();
        let usable = document
            .providers
            .values()
            .filter(|data| !data.complete_provider)
            .filter(|data| !data.rules.is_empty() || !data.raw_rules.is_empty());

        let broken: Vec<&String> = usable
            .clone()
            .flat_map(|data| {
                std::iter::once(&data.url_pattern)
                    .chain(&data.rules)
                    .chain(&data.raw_rules)
                    .chain(&data.exceptions)
            })
            .filter(|pattern| compiled(pattern).is_none())
            .collect();

        assert!(broken.is_empty(), "{broken:?}");
        assert_eq!(RuleSet::bundled().len(), usable.count());
    }

    #[test]
    fn rules_match_whole_parameter_names_case_insensitively() {
        let rules = RuleSet::parse(
            r#"{ "providers": { "site": {
                "urlPattern": "^https?:\\/\\/(?:[a-z0-9-]+\\.)*?site\\.com",
                "rules": ["si", "ref_?"],
                "rawRules": ["\\/ref=[^/?]*"],
                "exceptions": ["^https?:\\/\\/site\\.com\\/login"]
            } } }"#,
        )
        .unwrap();

        assert_eq!(
            rules.clean("https://www.site.com/a/ref=sr_1?SI=1&size=2&ref_=x#si=3"),
            "https://www.site.com/a?size=2#si=3"
        );
        assert_eq!(
            rules.clean("https://site.com/login?si=1"),
            "https://site.com/login?si=1"
        );
        assert_eq!(
            rules.clean("https://other.com/?si=1"),
            "https://other.com/?si=1"
        );
    }

    #[test]
    fn unusable_patterns_are_dropped_and_complete_providers_skipped() {
        let rules = RuleSet::parse(
            r#"{ "providers": {
                "ads": { "urlPattern": "^https?:\\/\\/ads\\.com", "completeProvider": true, "rules": ["x"] },
                "lookahead": { "urlPattern": "^https?:\\/\\/a\\.com", "rules": ["(?=x)x", "keep_out"] },
                "broken": { "urlPattern": "(", "rules": ["x"] }
            } }"#,
        )
        .unwrap();

        assert_eq!(rules.len(), 1);
        assert_eq!(
            rules.clean("https://a.com/?keep_out=1&x=2"),
            "https://a.com/?x=2"
        );
    }

    #[test]
    fn malformed_or_empty_documents_are_refused() {
        assert!(matches!(
            RuleSet::parse("not json"),
            Err(RulesError::Malformed(_))
        ));
        assert!(matches!(
            RuleSet::parse(r#"{ "providers": {} }"#),
            Err(RulesError::NoProviders)
        ));
    }
}
