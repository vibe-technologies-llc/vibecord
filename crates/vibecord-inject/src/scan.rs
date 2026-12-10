use std::str::FromStr;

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
}

impl Pattern {
    pub fn len(&self) -> usize {
        self.bytes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }

    fn anchor(&self) -> (usize, u8) {
        self.bytes
            .iter()
            .enumerate()
            .find_map(|(index, nibble)| match nibble {
                Nibble::Byte(value) => Some((index, *value)),
                Nibble::Any => None,
            })
            .expect("a pattern always has at least one fixed byte")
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

    pub fn find_from(&self, haystack: &[u8], start: usize) -> Option<usize> {
        let (offset, first) = self.anchor();

        let mut cursor = start + offset;

        while let Some(relative) = memchr_from(haystack, cursor, first) {
            let begin = relative - offset;

            if relative >= offset
                && begin + self.bytes.len() <= haystack.len()
                && self.matches_at(&haystack[begin..])
            {
                return Some(begin);
            }

            cursor = relative + 1;
        }

        None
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
        let mut found = Vec::new();
        let mut from = 0;

        while let Some(at) = self.find_from(haystack, from) {
            found.push(at);
            from = at + 1;
        }

        found
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FindResult {
    NotFound,
    Unique(usize),
    Ambiguous { first: usize, second: usize },
}

fn memchr_from(haystack: &[u8], from: usize, needle: u8) -> Option<usize> {
    haystack
        .get(from..)?
        .iter()
        .position(|byte| *byte == needle)
        .map(|index| from + index)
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

        Ok(Self { bytes })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pattern(text: &str) -> Pattern {
        text.parse().unwrap()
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
