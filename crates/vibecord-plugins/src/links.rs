const SCHEMES: &[&str] = &["https://", "http://"];

pub fn host_of(url: &str) -> Option<&str> {
    let rest = SCHEMES.iter().find_map(|scheme| url.strip_prefix(scheme))?;

    rest.split(['/', '?', '#']).next()
}

pub fn links_in(content: &str) -> impl Iterator<Item = &str> {
    content
        .match_indices("http")
        .map(|(start, _)| {
            let rest = &content[start..];
            let end = rest
                .find(|character: char| {
                    character.is_whitespace() || matches!(character, '<' | '>' | ')' | ']' | '|')
                })
                .unwrap_or(rest.len());

            rest[..end].trim_end_matches(['.', ',', '!', '"', '\'', '*', '_', '~'])
        })
        .filter(|link| host_of(link).is_some())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_lose_their_punctuation() {
        assert_eq!(
            links_in("a <https://a.example/x>, http://b.example/y! httpz").collect::<Vec<_>>(),
            vec!["https://a.example/x", "http://b.example/y"]
        );
    }
}
