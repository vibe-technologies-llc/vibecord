mod rules;

use http::Method;
use serde_json::Value;
use vibecord_plugin_api::{
    Dispatch, DispatchFlow, Effect, Fetch, FetchTarget, Fetched, HookContext, Notice, Plugin,
    PluginMeta, PluginSettings, RequestFlow, RequestHead, RestRequest, SettingSpec, Timestamp,
};

use self::rules::{RuleSet, strip_params};
use crate::{background, routes};

const DEFAULT_RULES_URL: &str =
    "https://raw.githubusercontent.com/ClearURLs/Rules/master/data.min.json";
const RULES_TAG: &str = "clearurls-rules";

const EXTRA_PARAMS: &[&str] = &[
    "fbclid",
    "gclid",
    "dclid",
    "gbraid",
    "wbraid",
    "msclkid",
    "mc_cid",
    "mc_eid",
    "igshid",
    "yclid",
    "twclid",
    "ttclid",
    "srsltid",
    "_hsenc",
    "_hsmi",
    "mkt_tok",
    "oly_anon_id",
    "oly_enc_id",
    "rb_clickid",
    "s_cid",
    "vero_conv",
    "vero_id",
    "wickedid",
    "ref_src",
    "ref_url",
];

const EXTRA_PREFIXES: &[&str] = &["utm_"];

const EXTRA_SITE_PARAMS: &[(&str, &[&str])] = &[
    ("youtube.com", &["si", "pp", "feature"]),
    ("youtu.be", &["si", "feature"]),
    ("spotify.com", &["si", "context", "nd"]),
    ("x.com", &["s", "t"]),
    ("twitter.com", &["s", "t"]),
    ("instagram.com", &["igsh", "img_index"]),
    (
        "tiktok.com",
        &[
            "_r",
            "_t",
            "is_from_webapp",
            "sender_device",
            "is_copy_url",
            "web_id",
        ],
    ),
    (
        "reddit.com",
        &[
            "share_id",
            "rdt",
            "correlation_id",
            "ref",
            "ref_campaign",
            "ref_source",
        ],
    ),
];

const TRAILING_PUNCTUATION: &[char] = &[
    '.', ',', '!', '?', ';', ':', '\'', '"', '*', '_', '~', '|', ']',
];

static META: PluginMeta = PluginMeta {
    id: "clear-urls",
    name: "Clear URLs",
    description: "Removes tracking parameters from links in messages you send, with the ClearURLs \
                  rules Vencord uses. Fetches their newest version from rules_url (GitHub) once \
                  per launch; an empty rules_url keeps the copy built into vibecord.",
    authors: &["vibecord"],
    enabled_by_default: true,
    required: false,
    message_commands: &[],
    chat_commands: &[],
    settings: &[SettingSpec::text(
        "rules_url",
        "Where the newest ClearURLs rules are fetched from; empty to never fetch them.",
        DEFAULT_RULES_URL,
    )],
};

#[derive(Default)]
pub struct ClearUrls {
    rules: Option<RuleSet>,
    rules_url: String,
    refreshed: bool,
    requested: Option<Timestamp>,
    configured: bool,
    effects: Vec<Effect>,
}

fn host_of(url: &str) -> Option<String> {
    let rest = url.split_once("://")?.1;
    let authority = rest.split(['/', '?', '#']).next()?;
    let host = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);
    let host = host.split(':').next()?;

    Some(host.to_ascii_lowercase())
}

fn host_under(host: &str, domain: &str) -> bool {
    host == domain
        || host
            .strip_suffix(domain)
            .is_some_and(|prefix| prefix.ends_with('.'))
}

fn is_extra_tracking(host: &str, key: &str) -> bool {
    EXTRA_PARAMS.contains(&key)
        || EXTRA_PREFIXES.iter().any(|prefix| key.starts_with(prefix))
        || EXTRA_SITE_PARAMS
            .iter()
            .any(|(domain, params)| host_under(host, domain) && params.contains(&key))
}

pub fn clean_url(rules: &RuleSet, url: &str) -> Option<String> {
    let host = host_of(url)?;
    let by_rules = rules.clean(url);

    let cleaned = strip_params(&by_rules, |key| is_extra_tracking(&host, key));

    (cleaned != url).then_some(cleaned)
}

fn url_extent(candidate: &str) -> usize {
    let mut end = candidate
        .find(|c: char| c.is_whitespace() || c == '<' || c == '>')
        .unwrap_or(candidate.len());

    loop {
        let url = &candidate[..end];

        let unbalanced_paren =
            url.ends_with(')') && url.matches(')').count() > url.matches('(').count();

        if !(url.ends_with(TRAILING_PUNCTUATION) || unbalanced_paren) {
            return end;
        }

        end -= 1;
    }
}

pub fn clean_text(rules: &RuleSet, text: &str) -> Option<String> {
    let mut output = String::with_capacity(text.len());
    let mut changed = false;
    let mut rest = text;

    while let Some(start) = rest.find("http") {
        let candidate = &rest[start..];

        if !(candidate.starts_with("https://") || candidate.starts_with("http://")) {
            output.push_str(&rest[..start + 4]);
            rest = &rest[start + 4..];
            continue;
        }

        let end = url_extent(candidate);
        let url = &candidate[..end];

        output.push_str(&rest[..start]);

        match clean_url(rules, url) {
            Some(cleaned) => {
                output.push_str(&cleaned);
                changed = true;
            }

            None => output.push_str(url),
        }

        rest = &candidate[end..];
    }

    output.push_str(rest);

    changed.then_some(output)
}

impl ClearUrls {
    fn fetch_rules(&mut self, now: Option<Timestamp>) {
        self.requested = now;

        let fetch = Fetch::web(Method::GET, self.rules_url.clone()).tagged(RULES_TAG);

        background::queue(&mut self.effects, vec![fetch]);
    }

    fn is_current(&self, answer: &Fetched) -> bool {
        matches!(&answer.fetch.target, FetchTarget::Web { url } if *url == self.rules_url)
    }

    fn refused(&mut self, reason: &str) {
        tracing::warn!(reason, "the fetched ClearURLs rules are not used");

        if self.rules_url != DEFAULT_RULES_URL {
            self.effects.push(Effect::Notify(Notice::new(
                "Clear URLs",
                format!("The rules from rules_url are not used: {reason}."),
            )));
        }
    }

    fn wants_refresh(&self, now: Timestamp) -> bool {
        !self.rules_url.is_empty()
            && !self.refreshed
            && self
                .requested
                .is_none_or(|since| !background::in_flight(since, now))
    }
}

impl Plugin for ClearUrls {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn configure(&mut self, settings: &PluginSettings) {
        let rules_url = settings.text("rules_url").trim();

        if rules_url == self.rules_url && self.configured {
            return;
        }

        let changed_mid_session = self.configured;

        self.rules_url = rules_url.to_owned();
        self.rules = None;
        self.refreshed = false;
        self.requested = None;
        self.configured = true;

        if changed_mid_session && !self.rules_url.is_empty() {
            self.fetch_rules(None);
        }
    }

    fn take_effects(&mut self) -> Vec<Effect> {
        std::mem::take(&mut self.effects)
    }

    fn wants_dispatch(&self, name: &str) -> bool {
        name == "READY" && !self.rules_url.is_empty() && !self.refreshed
    }

    fn on_dispatch(&mut self, context: HookContext<'_>, _event: &mut Dispatch) -> DispatchFlow {
        if self.wants_refresh(context.now) {
            self.fetch_rules(Some(context.now));
        }

        DispatchFlow::Forward
    }

    fn on_background_fetched(
        &mut self,
        _context: HookContext<'_>,
        fetched: &[Fetched],
    ) -> Vec<Dispatch> {
        let Some(answer) =
            Fetched::tagged(fetched, RULES_TAG).filter(|answer| self.is_current(answer))
        else {
            return Vec::new();
        };

        self.requested = None;

        if background::retry_later(answer) {
            return Vec::new();
        }

        self.refreshed = true;

        match answer.response() {
            Some(response) if response.is_success() => {
                match RuleSet::parse(response.text().unwrap_or_default()) {
                    Ok(fresh) => self.rules = Some(fresh),
                    Err(error) => self.refused(&error.to_string()),
                }
            }

            Some(response) => {
                let status = response.status;

                self.refused(&format!("the server answered HTTP {status}"));
            }

            None => {}
        }

        Vec::new()
    }

    fn wants_request(&self, head: &RequestHead) -> bool {
        routes::is_message_send(head) || routes::is_message_edit(head)
    }

    fn on_request(&mut self, _context: HookContext<'_>, request: &mut RestRequest) -> RequestFlow {
        let Some(Value::String(text)) = request
            .body
            .as_mut()
            .and_then(|body| body.get_mut("content"))
        else {
            return RequestFlow::Forward;
        };

        if !text.contains("http") {
            return RequestFlow::Forward;
        }

        let rules = self.rules.get_or_insert_with(RuleSet::bundled);

        if let Some(cleaned) = clean_text(rules, text) {
            *text = cleaned;
        }

        RequestFlow::Forward
    }
}

#[cfg(test)]
mod tests {
    use std::sync::LazyLock;

    use http::Method;
    use serde_json::json;
    use vibecord_plugin_api::{FetchError, FetchResponse, Session};

    use super::*;
    use crate::testing::{configured, context, fetches, notices, reconfigure, request};

    static BUNDLED: LazyLock<RuleSet> = LazyLock::new(RuleSet::bundled);

    fn clean(url: &str) -> Option<String> {
        clean_url(&BUNDLED, url)
    }

    fn ready() -> Dispatch {
        Dispatch::new("READY", Some(1), json!({}))
    }

    fn answered(fetch: Fetch, status: u16, body: &str) -> Fetched {
        Fetched {
            fetch,
            result: Ok(FetchResponse {
                status,
                content_type: Some("application/json".into()),
                body: body.as_bytes().to_vec(),
            }),
        }
    }

    fn send(plugin: &mut ClearUrls, content: &str) -> Value {
        let session = Session::default();
        let mut request = request(
            Method::POST,
            "/api/v9/channels/1/messages",
            json!({ "content": content }),
        );

        plugin.on_request(context(&session), &mut request);

        request.body.unwrap()["content"].clone()
    }

    #[test]
    fn strips_share_and_tracking_params() {
        assert_eq!(
            clean("https://youtu.be/dQw4w9WgXcQ?si=abc&t=42").as_deref(),
            Some("https://youtu.be/dQw4w9WgXcQ?t=42")
        );
        assert_eq!(
            clean("https://www.youtube.com/watch?v=1&pp=ygU&feature=shared").as_deref(),
            Some("https://www.youtube.com/watch?v=1")
        );
        assert_eq!(
            clean("https://open.spotify.com/track/1?si=zz&context=x").as_deref(),
            Some("https://open.spotify.com/track/1")
        );
        assert_eq!(
            clean("https://example.com/a?utm_source=x&utm_medium=y#top").as_deref(),
            Some("https://example.com/a#top")
        );
        assert_eq!(clean("https://example.com/a?si=keep"), None);
        assert_eq!(clean("https://example.com/a"), None);
    }

    #[test]
    fn applies_the_clearurls_providers() {
        assert_eq!(
            clean("https://www.amazon.com/dp/B0/ref=sr_1_1?crid=2&keywords=x&qid=1&th=1")
                .as_deref(),
            Some("https://www.amazon.com/dp/B0")
        );
        assert_eq!(
            clean("https://www.reddit.com/r/rust/comments/1/x/?share_id=a&utm_name=b").as_deref(),
            Some("https://www.reddit.com/r/rust/comments/1/x/")
        );
        assert_eq!(
            clean("https://www.instagram.com/p/x/?igsh=abc").as_deref(),
            Some("https://www.instagram.com/p/x/")
        );
        assert_eq!(
            clean("https://shop.example/?gclid=1&fbclid=2&id=3").as_deref(),
            Some("https://shop.example/?id=3")
        );
    }

    #[test]
    fn rewrites_urls_inside_text_and_keeps_surroundings() {
        assert_eq!(
            clean_text(&BUNDLED, "look (https://x.com/u/status/1?s=20&t=abc) and <https://open.spotify.com/track/1?si=zz>.").as_deref(),
            Some("look (https://x.com/u/status/1) and <https://open.spotify.com/track/1>.")
        );
        assert_eq!(
            clean_text(
                &BUNDLED,
                "wiki https://en.wikipedia.org/wiki/Rust_(language)?utm_campaign=a!"
            )
            .as_deref(),
            Some("wiki https://en.wikipedia.org/wiki/Rust_(language)!")
        );
        assert_eq!(clean_text(&BUNDLED, "nothing httpish here http"), None);
    }

    #[test]
    fn cleans_outgoing_message_content() {
        let mut plugin = configured(ClearUrls::default(), json!({}));

        assert_eq!(
            send(&mut plugin, "https://www.youtube.com/watch?v=1&si=2"),
            json!("https://www.youtube.com/watch?v=1")
        );
    }

    #[test]
    fn fetches_the_newest_rules_once_and_uses_them() {
        let session = Session::default();
        let mut plugin = configured(ClearUrls::default(), json!({}));

        assert!(plugin.wants_dispatch("READY"));

        plugin.on_dispatch(context(&session), &mut ready());

        let asked = fetches(&mut plugin);

        assert_eq!(asked.len(), 1);
        assert_eq!(
            asked[0].target,
            vibecord_plugin_api::FetchTarget::Web {
                url: DEFAULT_RULES_URL.into()
            }
        );

        plugin.on_dispatch(context(&session), &mut ready());

        assert!(fetches(&mut plugin).is_empty());

        let fresh = r#"{ "providers": { "site": {
            "urlPattern": "^https?:\\/\\/site\\.example", "rules": ["tracker"]
        } } }"#;

        plugin.on_background_fetched(context(&session), &[answered(asked[0].clone(), 200, fresh)]);

        assert!(!plugin.wants_dispatch("READY"));
        assert_eq!(
            send(&mut plugin, "https://site.example/?tracker=1&keep=2"),
            json!("https://site.example/?keep=2")
        );
    }

    #[test]
    fn a_failed_fetch_keeps_the_bundled_rules_and_asks_again() {
        let session = Session::default();
        let mut plugin = configured(ClearUrls::default(), json!({}));

        plugin.on_dispatch(context(&session), &mut ready());

        let asked = fetches(&mut plugin).remove(0);
        let failed = Fetched {
            fetch: asked.clone(),
            result: Err(FetchError::TimedOut {
                host: "raw.githubusercontent.com".into(),
            }),
        };

        plugin.on_background_fetched(context(&session), &[failed]);

        assert!(plugin.wants_dispatch("READY"));
        assert_eq!(
            send(&mut plugin, "https://youtu.be/x?si=1"),
            json!("https://youtu.be/x")
        );

        plugin.on_dispatch(context(&session), &mut ready());

        assert_eq!(fetches(&mut plugin).len(), 1);

        plugin.on_background_fetched(context(&session), &[answered(asked, 200, "not json")]);

        assert!(!plugin.wants_dispatch("READY"));
        assert_eq!(
            send(&mut plugin, "https://youtu.be/x?si=1"),
            json!("https://youtu.be/x")
        );
    }

    #[test]
    fn a_new_rules_url_drops_the_old_rules_and_fetches_at_once() {
        let session = Session::default();
        let mut plugin = configured(ClearUrls::default(), json!({}));

        plugin.on_dispatch(context(&session), &mut ready());

        let old = fetches(&mut plugin).remove(0);
        let mirror = "https://mirror.example/rules.json";

        reconfigure(&mut plugin, json!({ "rules_url": mirror }));

        let asked = fetches(&mut plugin);

        assert_eq!(
            asked[0].target,
            vibecord_plugin_api::FetchTarget::Web { url: mirror.into() }
        );

        let stale = r#"{ "providers": { "site": {
            "urlPattern": "^https?:\\/\\/site\\.example", "rules": ["tracker"]
        } } }"#;

        plugin.on_background_fetched(context(&session), &[answered(old, 200, stale)]);

        assert!(plugin.wants_dispatch("READY"));
        assert_eq!(
            send(&mut plugin, "https://site.example/?tracker=1"),
            json!("https://site.example/?tracker=1")
        );
    }

    #[test]
    fn an_empty_rules_url_never_fetches() {
        let session = Session::default();
        let mut plugin = configured(ClearUrls::default(), json!({ "rules_url": "" }));

        assert!(!plugin.wants_dispatch("READY"));

        plugin.on_dispatch(context(&session), &mut ready());

        assert!(fetches(&mut plugin).is_empty());
    }

    fn answer_from(url: &str, status: u16, body: &str) -> (ClearUrls, Vec<Notice>) {
        let session = Session::default();
        let mut plugin = configured(ClearUrls::default(), json!({ "rules_url": url }));

        plugin.on_dispatch(context(&session), &mut ready());

        let asked = fetches(&mut plugin).remove(0);

        plugin.on_background_fetched(context(&session), &[answered(asked, status, body)]);

        let given = notices(&mut plugin);

        (plugin, given)
    }

    #[test]
    fn a_rules_url_that_is_not_a_ruleset_gives_one_notice_and_links_stay_clean() {
        let (mut plugin, given) =
            answer_from("https://mirror.example/r.json", 200, "<html></html>");
        let (_, refused) = answer_from("https://mirror.example/r.json", 404, "");

        assert_eq!(given.len(), 1);
        assert!(given[0].body.contains("not the JSON document"));
        assert!(refused[0].body.contains("HTTP 404"));
        assert!(!plugin.wants_dispatch("READY"));
        assert_eq!(
            send(&mut plugin, "https://youtu.be/x?si=1"),
            json!("https://youtu.be/x")
        );
    }

    #[test]
    fn the_default_rules_url_is_only_logged() {
        let (_, given) = answer_from(DEFAULT_RULES_URL, 200, "<html></html>");

        assert!(given.is_empty());
    }
}
