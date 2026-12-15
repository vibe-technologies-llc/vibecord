use vibecord_plugin_api::{
    Condition, HookContext, Options, Plugin, PluginMeta, PluginSettings, SettingSpec, TextRule,
};

const ENGINE: &str = "engine";
const CUSTOM_URL: &str = "custom_url";
const CUSTOM: &str = "custom";
const QUERY_PLACEHOLDER: &str = "%s";
const GOOGLE_SEARCH: &str = "https://www.google.com/search?q=";

const ENGINE_OPTIONS: Options = &[
    ("duckduckgo", "DuckDuckGo"),
    ("brave", "Brave"),
    ("bing", "Bing"),
    ("startpage", "Startpage"),
    ("ecosia", "Ecosia"),
    ("kagi", "Kagi"),
    ("yahoo", "Yahoo"),
    ("yandex", "Yandex"),
    ("github", "GitHub"),
    (CUSTOM, "Custom"),
];

const ENGINE_TEMPLATES: [&str; 9] = [
    "https://duckduckgo.com/?q=%s",
    "https://search.brave.com/search?q=%s",
    "https://www.bing.com/search?q=%s",
    "https://www.startpage.com/do/search?query=%s",
    "https://www.ecosia.org/search?q=%s",
    "https://kagi.com/search?q=%s",
    "https://search.yahoo.com/search?p=%s",
    "https://yandex.com/search/?text=%s",
    "https://github.com/search?q=%s",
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
        SettingSpec::choice(
            ENGINE,
            "The search engine to use instead of Google.",
            "duckduckgo",
            ENGINE_OPTIONS,
        ),
        SettingSpec::text(
            CUSTOM_URL,
            "The search address, with %s where the search text goes \
             (https://example.com/search?q=%s).",
            "",
        )
        .accepting(TextRule::UrlTemplate {
            placeholder: QUERY_PLACEHOLDER,
        })
        .requires(&[Condition::Is(ENGINE, CUSTOM)]),
    ],
    message_commands: &[],
    chat_commands: &[],
};

#[derive(Default)]
pub struct ReplaceGoogleSearch {
    template: Option<String>,
}

fn template_for(engine: usize, custom: &str) -> Option<String> {
    match ENGINE_TEMPLATES.get(engine) {
        Some(template) => Some((*template).to_owned()),
        None => Some(custom.trim().to_owned()).filter(|custom| !custom.is_empty()),
    }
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
        self.template = template_for(settings.choice_index(ENGINE), settings.text(CUSTOM_URL));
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
    fn a_custom_engine_uses_its_own_address() {
        let mut custom = configured(
            ReplaceGoogleSearch::default(),
            json!({ "engine": "custom", "custom_url": "https://search.example/?term=%s&safe=off" }),
        );
        let mut empty = configured(
            ReplaceGoogleSearch::default(),
            json!({ "engine": "custom" }),
        );

        assert_eq!(
            opened(&mut custom, "https://www.google.com/search?q=cats"),
            "https://search.example/?term=cats&safe=off"
        );
        assert_eq!(
            opened(&mut empty, "https://www.google.com/search?q=cats"),
            "https://www.google.com/search?q=cats"
        );
    }

    #[test]
    fn a_custom_address_without_a_placeholder_is_refused() {
        let raw = json!({ "custom_url": "javascript:%s" });

        assert!(PluginSettings::resolve(META.settings, raw.as_object().unwrap()).is_err());
    }

    #[test]
    fn every_engine_but_custom_has_a_template() {
        assert_eq!(ENGINE_TEMPLATES.len() + 1, ENGINE_OPTIONS.len());
        assert_eq!(ENGINE_OPTIONS.last().map(|(value, _)| *value), Some(CUSTOM));
    }
}
