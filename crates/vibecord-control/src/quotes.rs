const CUSTOM_SEPARATOR: char = '|';

pub const PRESET_QUOTES: &[&str] = &[
    "Tuning the vibes…",
    "Untangling the gateway…",
    "Polishing every pixel by hand…",
    "Asking the proxy nicely…",
    "Counting snowflakes, one by one…",
    "Herding packets back into line…",
    "Brewing a fresh pot of bytes…",
    "Bribing the rate limiter…",
    "Teaching the hooks a new trick…",
    "Checking under the couch for unread messages…",
    "Sorting your servers by vibe…",
    "Loading, but with style…",
    "Dusting off the emoji drawer…",
    "Reminding the client who is in charge…",
    "Folding the settings page into a paper plane…",
];

pub fn quotes(presets: bool, custom: &str) -> Vec<&str> {
    let custom = custom
        .split(CUSTOM_SEPARATOR)
        .map(str::trim)
        .filter(|quote| !quote.is_empty());

    let presets: &[&str] = if presets { PRESET_QUOTES } else { &[] };

    presets.iter().copied().chain(custom).collect()
}
