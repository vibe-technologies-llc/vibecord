use vibecord_plugin_api::{
    HookContext, Plugin, PluginMeta, PluginSettings, SettingKind, SettingSpec,
};

const ENGINE: &str = "engine";
const CUSTOM_URL: &str = "custom_url";
const CUSTOM: &str = "custom";
const QUERY_PLACEHOLDER: &str = "%s";
const GOOGLE_SEARCH: &str = "https://www.google.com/search?q=";

const ENGINES: &[(&str, &str)] = &[
    ("duckduckgo", "https://duckduckgo.com/?q=%s"),
    ("brave", "https://search.brave.com/search?q=%s"),
    ("bing", "https://www.bing.com/search?q=%s"),
    ("startpage", "https://www.startpage.com/do/search?query=%s"),
    ("ecosia", "https://www.ecosia.org/search?q=%s"),
    ("kagi", "https://kagi.com/search?q=%s"),
    ("yahoo", "https://search.yahoo.com/search?p=%s"),
    ("yandex", "https://yandex.com/search/?text=%s"),
    ("github", "https://github.com/search?q=%s"),
];

const ENGINE_NAMES: &[&str] = &[
    "duckduckgo",
    "brave",
    "bing",
    "startpage",
    "ecosia",
    "kagi",
    "yahoo",
    "yandex",
    "github",
    CUSTOM,
];

static META: PluginMeta = PluginMeta {
    id: "replace-google-search",
    name: "Replace Google Search",
    description: "Sends the message menu's Search with Google to another search engine. Rewrites \
                  any link of the form google.com/search?q=… that Discord opens. Needs the \
                  injection layer.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    settings: &[
        SettingSpec {
            key: ENGINE,
            description: "The search engine to use instead of Google.",
            kind: SettingKind::Choice {
                default: "duckduckgo",
                options: ENGINE_NAMES,
            },
        },
        SettingSpec {
            key: CUSTOM_URL,
            description: "With engine set to custom: the search address, with %s where the \
                          search text goes (https://example.com/search?q=%s).",
            kind: SettingKind::Text { default: "" },
        },
    ],
    message_commands: &[],
    chat_commands: &[],
};

#[derive(Default)]
pub struct ReplaceGoogleSearch {
    template: Option<String>,
}

fn template_for(engine: &str, custom: &str) -> Option<String> {
    if engine == CUSTOM {
        let custom = custom.trim();
        let web = custom.starts_with("https://") || custom.starts_with("http://");

        return (web && custom.contains(QUERY_PLACEHOLDER)).then(|| custom.to_owned());
    }

    ENGINES
        .iter()
        .find(|(name, _)| *name == engine)
        .map(|(_, template)| (*template).to_owned())
}

pub fn replaced(link: &str, template: &str) -> Option<String> {
    let query = link.strip_prefix(GOOGLE_SEARCH)?;

    if query.is_empty() || query.contains(['&', '#', '?', '/']) {
        return None;
    }

    Some(template.replacen(QUERY_PLACEHOLDER, query, 1))
}

impl Plugin for ReplaceGoogleSearch {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn configure(&mut self, settings: &PluginSettings) {
        self.template = template_for(settings.text(ENGINE), settings.text(CUSTOM_URL));
    }

    fn on_open_link(&mut self, _context: HookContext<'_>, link: &mut String) {
        if let Some(template) = &self.template
            && let Some(search) = replaced(link, template)
        {
            *link = search;
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use vibecord_plugin_api::Session;

    use super::*;
    use crate::testing::{configured, context};

    fn opened(plugin: &mut ReplaceGoogleSearch, url: &str) -> String {
        let session = Session::default();
        let mut link = url.to_owned();

        plugin.on_open_link(context(&session), &mut link);

        link
    }

    #[test]
    fn a_google_search_goes_to_the_chosen_engine_with_its_text_kept_encoded() {
        let mut plugin = configured(ReplaceGoogleSearch::default(), json!({}));
        let mut brave = configured(ReplaceGoogleSearch::default(), json!({ "engine": "brave" }));

        assert_eq!(
            opened(
                &mut plugin,
                "https://www.google.com/search?q=rust%20gpui%3F"
            ),
            "https://duckduckgo.com/?q=rust%20gpui%3F"
        );
        assert_eq!(
            opened(&mut brave, "https://www.google.com/search?q=hello+world"),
            "https://search.brave.com/search?q=hello+world"
        );
    }

    #[test]
    fn other_links_and_fuller_google_links_stay_as_they_are() {
        let mut plugin = configured(ReplaceGoogleSearch::default(), json!({}));

        for link in [
            "https://www.google.com/search?q=a&tbm=isch",
            "https://www.google.com/search?q=",
            "https://www.google.com/maps?q=a",
            "https://google.com/search?q=a",
            "https://example.com/?q=a",
        ] {
            assert_eq!(opened(&mut plugin, link), link);
        }
    }

    #[test]
    fn a_custom_engine_needs_a_web_address_with_a_placeholder() {
        let mut custom = configured(
            ReplaceGoogleSearch::default(),
            json!({ "engine": "custom", "custom_url": "https://search.example/?term=%s&safe=off" }),
        );
        let mut broken = configured(
            ReplaceGoogleSearch::default(),
            json!({ "engine": "custom", "custom_url": "javascript:%s" }),
        );

        assert_eq!(
            opened(&mut custom, "https://www.google.com/search?q=cats"),
            "https://search.example/?term=cats&safe=off"
        );
        assert_eq!(
            opened(&mut broken, "https://www.google.com/search?q=cats"),
            "https://www.google.com/search?q=cats"
        );
    }
}
