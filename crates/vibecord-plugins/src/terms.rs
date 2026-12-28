use std::collections::HashSet;

use regex::{Regex, RegexBuilder};
use vibecord_plugin_api::Snowflake;

pub const REGEX_SIZE_LIMIT: usize = 1 << 20;

pub fn ids(text: &str) -> HashSet<Snowflake> {
    text.split([',', ' ', '\n'])
        .filter_map(|id| id.trim().parse().ok())
        .collect()
}

pub fn words(text: &str) -> Vec<&str> {
    text.split(',')
        .map(str::trim)
        .filter(|word| !word.is_empty())
        .collect()
}

pub fn pattern(source: &str, ignore_case: bool) -> Result<Regex, regex::Error> {
    RegexBuilder::new(source)
        .case_insensitive(ignore_case)
        .size_limit(REGEX_SIZE_LIMIT)
        .build()
}

pub fn whole_words(words: &[&str], ignore_case: bool) -> Option<Regex> {
    if words.is_empty() {
        return None;
    }

    let is_word = |c: char| c.is_alphanumeric() || c == '_';
    let source = words
        .iter()
        .map(|word| {
            let before = if word.starts_with(is_word) { r"\b" } else { "" };
            let after = if word.ends_with(is_word) { r"\b" } else { "" };

            format!("{before}{}{after}", regex::escape(word))
        })
        .collect::<Vec<_>>()
        .join("|");

    pattern(&source, ignore_case).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_are_split_and_words_matched_whole() {
        let words_found = words(" cat, c++ ,,");
        let regex = whole_words(&words_found, true).unwrap();

        assert_eq!(words_found, ["cat", "c++"]);
        assert_eq!(ids("1, x, 2").len(), 2);
        assert!(regex.is_match("a CAT!"));
        assert!(regex.is_match("I like c++."));
        assert!(!regex.is_match("concatenate"));
        assert!(whole_words(&[], true).is_none());
    }
}
