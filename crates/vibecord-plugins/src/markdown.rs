use serde_json::Value;

const FENCE: &str = "```";
const BROKEN_FENCE: &str = "`\u{200b}``";

pub fn code_block(language: &str, body: &str) -> String {
    format!("{FENCE}{language}\n{}\n{FENCE}", escape_fences(body))
}

pub fn escape_fences(text: &str) -> String {
    text.replace(FENCE, BROKEN_FENCE)
}

const MARKUP: &[char] = &[
    '\\', '`', '*', '_', '~', '|', '<', '>', '[', ']', '(', ')', '#',
];
const SILENCER: char = '\u{200b}';

pub fn literal(text: &str, limit: usize) -> String {
    let mut shown = String::new();
    let mut length = 0;
    let mut line_start = true;

    for character in text.chars() {
        if character.is_control() && character != '\n' {
            continue;
        }

        let escaped = MARKUP.contains(&character) || (line_start && character == '-');
        let added = 1 + usize::from(escaped) + usize::from(character == '@');

        if length + added > limit {
            shown.push('…');
            break;
        }

        if escaped {
            shown.push('\\');
        }

        shown.push(character);

        if character == '@' {
            shown.push(SILENCER);
        }

        length += added;
        line_start = character == '\n' || (line_start && character.is_whitespace());
    }

    shown
}

pub fn subtext(text: &str) -> String {
    text.lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| format!("-# {line}"))
        .collect::<Vec<_>>()
        .join("\n")
}

pub fn readable_mentions(content: &str, message: &Value) -> String {
    let mut readable = content.to_owned();

    for user in message
        .get("mentions")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let Some(id) = user.get("id").and_then(Value::as_str) else {
            continue;
        };

        let name = ["global_name", "username"]
            .iter()
            .find_map(|key| user.get(*key).and_then(Value::as_str))
            .unwrap_or(id);

        for form in [format!("<@{id}>"), format!("<@!{id}>")] {
            readable = readable.replace(&form, &format!("@{name}"));
        }
    }

    custom_emoji_names(&readable)
}

fn custom_emoji_names(text: &str) -> String {
    let mut output = String::with_capacity(text.len());
    let mut rest = text;

    while let Some(start) = rest.find('<') {
        output.push_str(&rest[..start]);

        let candidate = &rest[start..];

        match emoji_name(candidate) {
            Some((name, consumed)) => {
                output.push(':');
                output.push_str(name);
                output.push(':');
                rest = &candidate[consumed..];
            }

            None => {
                output.push('<');
                rest = &candidate[1..];
            }
        }
    }

    output.push_str(rest);
    output
}

fn emoji_name(candidate: &str) -> Option<(&str, usize)> {
    let end = candidate.find('>')?;
    let inner = &candidate[1..end];
    let inner = inner.strip_prefix('a').unwrap_or(inner);
    let mut parts = inner.strip_prefix(':')?.split(':');

    let name = parts.next()?;
    let id = parts.next()?;

    let valid = !name.is_empty()
        && name.chars().all(|c| c.is_alphanumeric() || c == '_')
        && !id.is_empty()
        && id.bytes().all(|b| b.is_ascii_digit())
        && parts.next().is_none();

    valid.then_some((name, end + 1))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn subtext_prefixes_every_non_blank_line() {
        assert_eq!(subtext("a\n\nb"), "-# a\n-# b");
    }

    #[test]
    fn literal_text_keeps_no_markup_or_mentions_and_is_cut() {
        assert_eq!(
            literal("@everyone <@5> **a** [x](y)\u{7}\n- b", 100),
            "@\u{200b}everyone \\<@\u{200b}5\\> \\*\\*a\\*\\* \\[x\\]\\(y\\)\n\\- b"
        );
        assert_eq!(literal("abcdef", 3), "abc…");
        assert_eq!(literal("ab*", 3), "ab…");
    }

    #[test]
    fn mentions_and_custom_emoji_become_plain_text() {
        let message =
            json!({ "mentions": [{ "id": "5", "username": "kim", "global_name": "Kim" }] });

        assert_eq!(
            readable_mentions(
                "hi <@5> and <@!5> <:wave:123> <a:spin:456> <#9> a<b",
                &message
            ),
            "hi @Kim and @Kim :wave: :spin: <#9> a<b"
        );
    }
}
