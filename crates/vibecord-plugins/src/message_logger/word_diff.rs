use std::ops::Range;

const LARGEST_TABLE: usize = 1_000_000;
const WORD_WEIGHT: u32 = 1000;
const SPACE_WEIGHT: u32 = 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Hunk<'a> {
    Same(&'a str),
    Changed { removed: &'a str, added: &'a str },
}

#[derive(Clone, Debug)]
struct Pair {
    old: Range<usize>,
    new: Range<usize>,
}

pub(super) fn tokens(text: &str) -> Vec<&str> {
    let mut tokens = Vec::new();
    let mut start = 0;
    let mut spacing = None;

    for (at, character) in text.char_indices() {
        let space = character.is_whitespace();

        if spacing.is_some_and(|spacing| spacing != space) {
            tokens.push(&text[start..at]);
            start = at;
        }

        spacing = Some(space);
    }

    if start < text.len() {
        tokens.push(&text[start..]);
    }

    tokens
}

pub(super) fn diff<'a>(old: &'a str, new: &'a str) -> Option<Vec<Hunk<'a>>> {
    let old_tokens = tokens(old);
    let new_tokens = tokens(new);

    if old_tokens.len().saturating_mul(new_tokens.len()) > LARGEST_TABLE {
        return None;
    }

    let pairs = common(&old_tokens, &new_tokens);
    let shares_a_word = pairs.iter().any(|pair| !is_space(&old[pair.old.clone()]));

    shares_a_word.then(|| hunks(old, new, joined_replacements(old, new, pairs)))
}

fn is_space(text: &str) -> bool {
    text.chars().all(char::is_whitespace)
}

fn weight(token: &str) -> u32 {
    if is_space(token) {
        SPACE_WEIGHT
    } else {
        WORD_WEIGHT
    }
}

fn offsets(tokens: &[&str]) -> Vec<Range<usize>> {
    tokens
        .iter()
        .scan(0, |end, token| {
            let start = *end;

            *end += token.len();

            Some(start..*end)
        })
        .collect()
}

fn common(old: &[&str], new: &[&str]) -> Vec<Pair> {
    let width = new.len() + 1;
    let mut best = vec![0_u32; (old.len() + 1) * width];

    for i in (0..old.len()).rev() {
        for j in (0..new.len()).rev() {
            let skipped = best[(i + 1) * width + j].max(best[i * width + j + 1]);
            let taken = if old[i] == new[j] {
                best[(i + 1) * width + j + 1] + weight(old[i])
            } else {
                0
            };

            best[i * width + j] = skipped.max(taken);
        }
    }

    let old_at = offsets(old);
    let new_at = offsets(new);

    let mut pairs = Vec::new();
    let (mut i, mut j) = (0, 0);

    while i < old.len() && j < new.len() {
        if old[i] == new[j] && best[i * width + j] == best[(i + 1) * width + j + 1] + weight(old[i])
        {
            pairs.push(Pair {
                old: old_at[i].clone(),
                new: new_at[j].clone(),
            });
            i += 1;
            j += 1;
        } else if best[(i + 1) * width + j] >= best[i * width + j + 1] {
            i += 1;
        } else {
            j += 1;
        }
    }

    pairs
}

fn joined_replacements(old: &str, new: &str, pairs: Vec<Pair>) -> Vec<Pair> {
    let mut kept: Vec<Pair> = Vec::new();
    let mut remaining = pairs.into_iter().peekable();

    while let Some(pair) = remaining.next() {
        let (old_before, new_before) = kept
            .last()
            .map_or((0, 0), |last| (last.old.end, last.new.end));
        let (old_after, new_after) = remaining.peek().map_or((old.len(), new.len()), |next| {
            (next.old.start, next.new.start)
        });

        let space = &old[pair.old.clone()];
        let replaced_before = pair.old.start > old_before && pair.new.start > new_before;
        let replaced_after = old_after > pair.old.end && new_after > pair.new.end;

        let between_replacements =
            is_space(space) && !space.contains('\n') && replaced_before && replaced_after;

        if !between_replacements {
            kept.push(pair);
        }
    }

    kept
}

fn hunks<'a>(old: &'a str, new: &'a str, pairs: Vec<Pair>) -> Vec<Hunk<'a>> {
    let end = Pair {
        old: old.len()..old.len(),
        new: new.len()..new.len(),
    };

    let mut hunks = Vec::new();
    let mut same = 0..0;
    let mut old_at = 0;

    let mut new_at = 0;

    for pair in pairs.into_iter().chain([end]) {
        if pair.old.start > old_at || pair.new.start > new_at {
            if !same.is_empty() {
                hunks.push(Hunk::Same(&new[same.clone()]));
            }

            hunks.push(Hunk::Changed {
                removed: &old[old_at..pair.old.start],
                added: &new[new_at..pair.new.start],
            });
            same = pair.new.start..pair.new.start;
        }

        same.end = pair.new.end;
        old_at = pair.old.end;
        new_at = pair.new.end;
    }

    if !same.is_empty() {
        hunks.push(Hunk::Same(&new[same]));
    }

    hunks
}

#[cfg(test)]
mod tests {
    use super::*;

    fn changed<'a>(removed: &'a str, added: &'a str) -> Hunk<'a> {
        Hunk::Changed { removed, added }
    }

    #[test]
    fn text_splits_into_words_and_the_space_between_them() {
        assert_eq!(tokens(" a  bé\nc"), [" ", "a", "  ", "bé", "\n", "c"]);
        assert_eq!(tokens(""), [""; 0]);
    }

    #[test]
    fn adjacent_changes_are_joined() {
        assert_eq!(
            diff("keep one two end", "keep three four end"),
            Some(vec![
                Hunk::Same("keep "),
                changed("one two", "three four"),
                Hunk::Same(" end"),
            ])
        );
        assert_eq!(
            diff("a d", "a b c d"),
            Some(vec![Hunk::Same("a "), changed("", "b c "), Hunk::Same("d"),])
        );
    }

    #[test]
    fn words_are_matched_before_spaces() {
        assert_eq!(
            diff("a b c", "x y a"),
            Some(vec![
                changed("", "x y "),
                Hunk::Same("a"),
                changed(" b c", ""),
            ])
        );
    }

    #[test]
    fn unrelated_or_huge_texts_are_not_compared() {
        let long = "word ".repeat(600);

        assert_eq!(diff("one two", "three four"), None);
        assert_eq!(diff("", "three"), None);
        assert_eq!(diff(&long, &long), None);
    }
}
