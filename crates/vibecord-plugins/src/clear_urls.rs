use serde_json::Value;
use vibecord_plugin_api::{HookContext, Plugin, PluginMeta, RequestFlow, RequestHead, RestRequest};

use crate::routes;

const TRACKING_PARAMS: &[&str] = &[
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

const TRACKING_PREFIXES: &[&str] = &["utm_"];

const SITE_PARAMS: &[(&str, &[&str])] = &[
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
    description: "Removes tracking parameters from links in messages you send.",
    authors: &["vibecord"],
    enabled_by_default: true,
    required: false,
    message_commands: &[],
    chat_commands: &[],
    settings: &[],
};

pub struct ClearUrls;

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

fn is_tracking(host: &str, key: &str) -> bool {
    TRACKING_PARAMS.contains(&key)
        || TRACKING_PREFIXES
            .iter()
            .any(|prefix| key.starts_with(prefix))
        || SITE_PARAMS
            .iter()
            .any(|(domain, params)| host_under(host, domain) && params.contains(&key))
}

pub fn clean_url(url: &str) -> Option<String> {
    let host = host_of(url)?;

    let (without_fragment, fragment) = match url.split_once('#') {
        Some((before, after)) => (before, Some(after)),
        None => (url, None),
    };
    let (base, query) = without_fragment.split_once('?')?;

    let pairs: Vec<&str> = query.split('&').filter(|pair| !pair.is_empty()).collect();
    let kept: Vec<&str> = pairs
        .iter()
        .copied()
        .filter(|pair| !is_tracking(&host, pair.split('=').next().unwrap_or_default()))
        .collect();

    if kept.len() == pairs.len() {
        return None;
    }

    let mut cleaned = base.to_owned();

    if !kept.is_empty() {
        cleaned.push('?');
        cleaned.push_str(&kept.join("&"));
    }

    if let Some(fragment) = fragment {
        cleaned.push('#');
        cleaned.push_str(fragment);
    }

    Some(cleaned)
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

pub fn clean_text(text: &str) -> Option<String> {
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

        match clean_url(url) {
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

impl Plugin for ClearUrls {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn wants_request(&self, head: &RequestHead) -> bool {
        routes::is_message_send(head) || routes::is_message_edit(head)
    }

    fn on_request(&mut self, _context: HookContext<'_>, request: &mut RestRequest) -> RequestFlow {
        let content = request
            .body
            .as_mut()
            .and_then(|body| body.get_mut("content"));

        if let Some(Value::String(text)) = content
            && let Some(cleaned) = clean_text(text)
        {
            *text = cleaned;
        }

        RequestFlow::Forward
    }
}

#[cfg(test)]
mod tests {
    use http::Method;
    use serde_json::json;
    use vibecord_plugin_api::Session;

    use super::*;
    use crate::testing::{context, request};

    #[test]
    fn strips_global_and_site_specific_params() {
        assert_eq!(
            clean_url("https://youtu.be/dQw4w9WgXcQ?si=abc&t=42").as_deref(),
            Some("https://youtu.be/dQw4w9WgXcQ?t=42")
        );
        assert_eq!(
            clean_url("https://example.com/a?utm_source=x&utm_medium=y#top").as_deref(),
            Some("https://example.com/a#top")
        );
        assert_eq!(clean_url("https://example.com/a?si=keep"), None);
        assert_eq!(clean_url("https://example.com/a"), None);
    }

    #[test]
    fn rewrites_urls_inside_text_and_keeps_surroundings() {
        assert_eq!(
            clean_text("look (https://x.com/u/status/1?s=20&t=abc) and <https://open.spotify.com/track/1?si=zz>.").as_deref(),
            Some("look (https://x.com/u/status/1) and <https://open.spotify.com/track/1>.")
        );
        assert_eq!(
            clean_text("wiki https://en.wikipedia.org/wiki/Rust_(language)?utm_campaign=a!")
                .as_deref(),
            Some("wiki https://en.wikipedia.org/wiki/Rust_(language)!")
        );
        assert_eq!(clean_text("nothing httpish here http"), None);
    }

    #[test]
    fn cleans_outgoing_message_content() {
        let session = Session::default();
        let mut send = request(
            Method::POST,
            "/api/v9/channels/1/messages",
            json!({ "content": "https://www.youtube.com/watch?v=1&si=2" }),
        );

        ClearUrls.on_request(context(&session), &mut send);

        assert_eq!(
            send.body.unwrap()["content"],
            json!("https://www.youtube.com/watch?v=1")
        );
    }
}
