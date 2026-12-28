pub const QUERY_PLACEHOLDER: &str = "%s";

pub const TEMPLATES: [(&str, &str); 9] = [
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
