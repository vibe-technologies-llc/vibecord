use std::borrow::Cow;

const FENCE: &str = "```";
const SCHEME_END: &str = "://";
const COMMAND_PREFIXES: &str = "/!?.$%&-=+~;,";
const TRAILING_PUNCTUATION: &[char] = &['.', ',', '!', '?', ';', ':', ')', '"', '\''];
const SENTENCE_ENDS: &[char] = &['.', '!', '?'];
const INSIDE_NAMES: &[char] = &['.', '_', '/', '@', '\\'];
const ABBREVIATIONS: &[&str] = &["vs"];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Segment<'a> {
    Prose(&'a str),
    Verbatim(&'a str),
}

pub fn is_command_like(content: &str) -> bool {
    let token = content.trim();

    token.len() > 1
        && !token.contains(char::is_whitespace)
        && token.starts_with(|first| COMMAND_PREFIXES.contains(first))
}

pub fn rewrite(content: &str, mut step: impl FnMut(Segment<'_>) -> Cow<'_, str>) -> Option<String> {
    if is_command_like(content) {
        return None;
    }

    let mut output = String::with_capacity(content.len());

    for segment in segments(content) {
        output.push_str(&step(segment));
    }

    (output != content).then_some(output)
}

pub fn segments(content: &str) -> Vec<Segment<'_>> {
    let mut found = Vec::new();
    let mut prose_start = 0;
    let mut at = 0;

    while at < content.len() {
        match verbatim_at(content, at) {
            Some(length) => {
                if prose_start < at {
                    found.push(Segment::Prose(&content[prose_start..at]));
                }

                found.push(Segment::Verbatim(&content[at..at + length]));
                at += length;
                prose_start = at;
            }

            None => at += content[at..].chars().next().map_or(1, char::len_utf8),
        }
    }

    if prose_start < content.len() {
        found.push(Segment::Prose(&content[prose_start..]));
    }

    found
}

fn verbatim_at(content: &str, at: usize) -> Option<usize> {
    let rest = &content[at..];
    let starts_word = !content[..at].ends_with(char::is_alphanumeric);

    match rest.chars().next()? {
        '`' => code_length(rest),
        '<' => markup_length(rest),
        ':' => shortcode_length(rest),
        '@' | '#' if starts_word => mention_length(rest),
        first if first.is_ascii_alphabetic() && starts_word => url_length(rest),
        _ => None,
    }
}

pub fn code_length(rest: &str) -> Option<usize> {
    if let Some(body) = rest.strip_prefix(FENCE) {
        return Some(
            body.find(FENCE)
                .map_or(rest.len(), |close| close + 2 * FENCE.len()),
        );
    }

    let ticks = rest.len() - rest.trim_start_matches('`').len();
    let close = rest[ticks..].find(&rest[..ticks])?;

    Some(ticks + close + ticks)
}

fn markup_length(rest: &str) -> Option<usize> {
    let close = rest.find('>')?;
    let inner = &rest[1..close];

    let spaced = inner.contains(char::is_whitespace);
    let tagged = inner.starts_with(|first: char| first.is_ascii_digit() || "/@#:".contains(first));

    (!inner.is_empty()
        && !inner.contains('\n')
        && !inner.starts_with(char::is_whitespace)
        && (!spaced || tagged))
        .then_some(close + 1)
}

fn shortcode_length(rest: &str) -> Option<usize> {
    let body = &rest[1..];
    let length = body.find(|c: char| !(c.is_ascii_alphanumeric() || "_+-".contains(c)))?;

    (length >= 2 && body[length..].starts_with(':')).then_some(length + 2)
}

fn until_space(rest: &str) -> usize {
    let end = rest
        .find(|c: char| c.is_whitespace() || c == '<')
        .unwrap_or(rest.len());

    rest[..end].trim_end_matches(TRAILING_PUNCTUATION).len()
}

fn mention_length(rest: &str) -> Option<usize> {
    rest[1..]
        .starts_with(char::is_alphanumeric)
        .then(|| until_space(rest))
}

fn url_length(rest: &str) -> Option<usize> {
    let scheme = rest.find(|c: char| !(c.is_ascii_alphanumeric() || "+.-".contains(c)))?;

    rest[scheme..]
        .starts_with(SCHEME_END)
        .then(|| until_space(rest))
}

#[derive(Clone, Copy, Debug)]
pub struct Sentences {
    starting: bool,
    ended: bool,
}

impl Default for Sentences {
    fn default() -> Self {
        Self {
            starting: true,
            ended: false,
        }
    }
}

impl Sentences {
    pub fn capitalised<'a>(&mut self, segment: Segment<'a>) -> Cow<'a, str> {
        let text = match segment {
            Segment::Prose(text) => text,

            Segment::Verbatim(text) => {
                self.starting = false;
                self.ended = false;

                return Cow::Borrowed(text);
            }
        };

        let mut output = String::with_capacity(text.len());
        let mut word = String::new();

        for (at, current) in text.char_indices() {
            let mut written = Cow::Borrowed(&text[at..at + current.len_utf8()]);

            if current.is_alphanumeric() {
                if self.starting && may_capitalise(&text[at..]) {
                    written = Cow::Owned(current.to_uppercase().collect());
                }

                self.starting = false;
                self.ended = false;
            } else if SENTENCE_ENDS.contains(&current) {
                self.ended = !is_abbreviation(&word);
            } else if current.is_whitespace() {
                self.starting |= self.ended;
            }

            if current.is_whitespace() {
                word.clear();
            } else {
                word.push(current);
            }

            output.push_str(&written);
        }

        Cow::Owned(output)
    }
}

fn may_capitalise(from_word: &str) -> bool {
    let token = from_word
        .split(char::is_whitespace)
        .next()
        .unwrap_or_default()
        .trim_end_matches(TRAILING_PUNCTUATION);

    !token.contains(INSIDE_NAMES) && !token.contains(char::is_uppercase)
}

fn is_abbreviation(word: &str) -> bool {
    let word = word.trim_end_matches('.');

    word.contains('.') || ABBREVIATIONS.contains(&word)
}

pub fn capitalised(content: &str) -> Option<String> {
    let mut sentences = Sentences::default();

    rewrite(content, |segment| sentences.capitalised(segment))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn code_links_markup_and_names_are_not_prose() {
        let verbatim: Vec<_> = segments(
            "a `b` ```\nc\n``` https://d.e/f?g. <@1> <:h:2> :smile: @everyone #chat </x y:3> a < b > c",
        )
        .into_iter()
        .filter_map(|segment| match segment {
            Segment::Verbatim(text) => Some(text),
            Segment::Prose(_) => None,
        })
        .collect();

        assert_eq!(
            verbatim,
            [
                "`b`",
                "```\nc\n```",
                "https://d.e/f?g",
                "<@1>",
                "<:h:2>",
                ":smile:",
                "@everyone",
                "#chat",
                "</x y:3>",
            ]
        );
    }

    #[test]
    fn a_lone_command_is_left_alone() {
        assert!(is_command_like("!play"));
        assert!(is_command_like(" .help "));
        assert!(!is_command_like("!play this"));
        assert!(!is_command_like("play"));
        assert!(!is_command_like("?"));
    }

    #[test]
    fn sentence_starts_are_capitalised() {
        let capital = |text: &str| capitalised(text).unwrap_or_else(|| text.to_owned());

        assert_eq!(capital("hi. ok"), "Hi. Ok");
        assert_eq!(capital("why? \"because\"! fine"), "Why? \"Because\"! Fine");
        assert_eq!(capital("**bold** start"), "**Bold** start");
        assert_eq!(
            capital("one.two e.g. this vs. that"),
            "one.two e.g. this vs. that"
        );
        assert_eq!(capital("iPhone is here"), "iPhone is here");
        assert_eq!(capital("`code` is first. then"), "`code` is first. Then");
        assert_eq!(capital("<@1> hello"), "<@1> hello");
        assert_eq!(capital(":fire: hot"), ":fire: hot");
        assert_eq!(
            capital("https://a.example is up"),
            "https://a.example is up"
        );
        assert_eq!(capitalised("?help"), None);
    }
}
