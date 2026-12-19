use std::{fmt, str::FromStr};

use memchr::memmem::Finder;

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum PatternError {
    #[error("pattern is empty")]
    Empty,
    #[error("byte {token:?} in a pattern is neither two hex digits nor a `?` wildcard")]
    InvalidToken { token: String },
    #[error("a pattern may not begin or end with a wildcard")]
    EdgeWildcard,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Nibble {
    Byte(u8),
    Any,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pattern {
    bytes: Vec<Nibble>,
    anchor_at: usize,
    anchor: Vec<u8>,
}

fn longest_fixed_run(bytes: &[Nibble]) -> (usize, Vec<u8>) {
    let mut best: (usize, Vec<u8>) = (0, Vec::new());
    let mut run: (usize, Vec<u8>) = (0, Vec::new());

    for (index, nibble) in bytes.iter().enumerate() {
        match nibble {
            Nibble::Byte(value) => {
                if run.1.is_empty() {
                    run.0 = index;
                }

                run.1.push(*value);
            }

            Nibble::Any => run.1.clear(),
        }

        if run.1.len() > best.1.len() {
            best = run.clone();
        }
    }

    best
}

impl Pattern {
    pub fn len(&self) -> usize {
        self.bytes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }

    pub fn filled_with(&self, fill: u8) -> Vec<u8> {
        self.bytes
            .iter()
            .map(|nibble| match nibble {
                Nibble::Byte(value) => *value,
                Nibble::Any => fill,
            })
            .collect()
    }

    pub fn matches(&self, code: &[u8]) -> bool {
        code.len() >= self.bytes.len() && self.matches_at(code)
    }

    fn matches_at(&self, haystack: &[u8]) -> bool {
        self.bytes
            .iter()
            .zip(haystack)
            .all(|(nibble, byte)| match nibble {
                Nibble::Byte(value) => value == byte,
                Nibble::Any => true,
            })
    }

    fn next_match(&self, finder: &Finder, haystack: &[u8], start: usize) -> Option<usize> {
        let mut cursor = start + self.anchor_at;

        while let Some(relative) = haystack.get(cursor..).and_then(|rest| finder.find(rest)) {
            let begin = cursor + relative - self.anchor_at;

            if begin + self.bytes.len() <= haystack.len() && self.matches_at(&haystack[begin..]) {
                return Some(begin);
            }

            cursor += relative + 1;
        }

        None
    }

    pub fn find_from(&self, haystack: &[u8], start: usize) -> Option<usize> {
        self.next_match(&Finder::new(&self.anchor), haystack, start)
    }

    pub fn find_unique(&self, haystack: &[u8]) -> FindResult {
        let Some(first) = self.find_from(haystack, 0) else {
            return FindResult::NotFound;
        };

        match self.find_from(haystack, first + 1) {
            None => FindResult::Unique(first),
            Some(second) => FindResult::Ambiguous { first, second },
        }
    }

    pub fn find_all(&self, haystack: &[u8]) -> Vec<usize> {
        let finder = Finder::new(&self.anchor);

        let mut found = Vec::new();
        let mut from = 0;

        while let Some(at) = self.next_match(&finder, haystack, from) {
            found.push(at);
            from = at + 1;
        }

        found
    }
}

impl fmt::Display for Pattern {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (index, nibble) in self.bytes.iter().enumerate() {
            if index > 0 {
                formatter.write_str(" ")?;
            }

            match nibble {
                Nibble::Byte(value) => write!(formatter, "{value:02x}")?,
                Nibble::Any => formatter.write_str("?")?,
            }
        }

        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FindResult {
    NotFound,
    Unique(usize),
    Ambiguous { first: usize, second: usize },
}

impl FromStr for Pattern {
    type Err = PatternError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let bytes = text
            .split_whitespace()
            .map(|token| match token {
                "?" | "??" => Ok(Nibble::Any),

                hex if hex.len() == 2 => {
                    u8::from_str_radix(hex, 16).map(Nibble::Byte).map_err(|_| {
                        PatternError::InvalidToken {
                            token: token.to_owned(),
                        }
                    })
                }

                _ => Err(PatternError::InvalidToken {
                    token: token.to_owned(),
                }),
            })
            .collect::<Result<Vec<_>, _>>()?;

        if bytes.is_empty() {
            return Err(PatternError::Empty);
        }

        if bytes.first() == Some(&Nibble::Any) || bytes.last() == Some(&Nibble::Any) {
            return Err(PatternError::EdgeWildcard);
        }

        let (anchor_at, anchor) = longest_fixed_run(&bytes);

        Ok(Self {
            bytes,
            anchor_at,
            anchor,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pattern(text: &str) -> Pattern {
        text.parse().unwrap()
    }

    #[test]
    fn the_longest_fixed_run_anchors_the_search() {
        let parsed = pattern("53 ? 48 89 fb ? 41");

        assert_eq!(parsed.anchor_at, 2);
        assert_eq!(parsed.anchor, [0x48, 0x89, 0xfb]);
        assert_eq!(
            parsed.find_all(&[
                0x53, 0, 0x48, 0x89, 0xfb, 0, 0x41, 0x53, 1, 0x48, 0x89, 0xfb, 2, 0x41
            ]),
            [0, 7]
        );
        assert_eq!(parsed.find_from(&[0x48, 0x89, 0xfb, 0, 0x41], 0), None);
    }

    #[test]
    fn parses_hex_and_wildcards() {
        let parsed = pattern("48 8B ? ? E8");

        assert_eq!(parsed.len(), 5);
        assert_eq!("".parse::<Pattern>(), Err(PatternError::Empty));
        assert_eq!("? 48".parse::<Pattern>(), Err(PatternError::EdgeWildcard));
        assert_eq!("48 ?".parse::<Pattern>(), Err(PatternError::EdgeWildcard));
        assert_eq!(
            "48 ZZ".parse::<Pattern>(),
            Err(PatternError::InvalidToken { token: "ZZ".into() })
        );
    }

    #[test]
    fn finds_unique_match_with_wildcards() {
        let haystack = [0x90, 0x48, 0x8b, 0x05, 0x11, 0xe8, 0x90];

        assert_eq!(
            pattern("48 8B ? ? E8").find_unique(&haystack),
            FindResult::Unique(1)
        );
        assert_eq!(
            pattern("48 8B 05 11 E8").find_unique(&haystack),
            FindResult::Unique(1)
        );
        assert_eq!(
            pattern("48 8B 05 12 E8").find_unique(&haystack),
            FindResult::NotFound
        );
    }

    #[test]
    fn reports_ambiguity_and_lists_all_hits() {
        let haystack = [0xe8, 0x00, 0xe8, 0x00, 0xe8, 0x01];

        assert_eq!(
            pattern("E8 00").find_unique(&haystack),
            FindResult::Ambiguous {
                first: 0,
                second: 2
            }
        );
        assert_eq!(pattern("E8").find_all(&haystack), vec![0, 2, 4]);
        assert_eq!(
            pattern("E8 01").find_unique(&haystack),
            FindResult::Unique(4)
        );
    }

    #[test]
    fn anchor_skips_leading_wildcards_without_false_matches() {
        let haystack = [0x00, 0xab, 0xff, 0xcd, 0xab, 0xcd];

        assert_eq!(
            pattern("AB ? CD").find_unique(&haystack),
            FindResult::Unique(1)
        );
        assert_eq!(
            pattern("AB CD").find_unique(&haystack),
            FindResult::Unique(4)
        );
    }
}
