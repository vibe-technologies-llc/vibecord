use std::ops::Range;

use serde_json::Value;
use vibecord_plugin_api::{
    Dispatch, DispatchFlow, HookContext, Plugin, PluginMeta, RequestHead, RestResponse, Session,
};

use crate::{carriers, markdown, prose, routes};

const CONTENT_LIMIT: usize = 4000;
const COLUMN_LIMIT: usize = 20;
const FENCE: &str = "```";
const QUOTES: &[&str] = &["> ", ">>> "];

static META: PluginMeta = PluginMeta {
    id: "markdown-tables",
    name: "Markdown Tables",
    description: "Shows tables in other people's messages as aligned code blocks. Your own messages are left as typed, so that editing one keeps your text.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[],
    chat_commands: &[],
    settings: &[],
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Alignment {
    Left,
    Right,
    Center,
}

impl Alignment {
    fn of(delimiter: &str) -> Option<Self> {
        let leading = delimiter.starts_with(':');
        let trailing = delimiter.ends_with(':');
        let dashes = delimiter.strip_prefix(':').unwrap_or(delimiter);
        let dashes = dashes.strip_suffix(':').unwrap_or(dashes);

        if dashes.is_empty() || !dashes.bytes().all(|byte| byte == b'-') {
            return None;
        }

        Some(match (leading, trailing) {
            (true, true) => Self::Center,
            (false, true) => Self::Right,
            _ => Self::Left,
        })
    }

    fn pad(self, cell: &str, width: usize) -> String {
        match self {
            Self::Left => format!("{cell:<width$}"),
            Self::Right => format!("{cell:>width$}"),
            Self::Center => format!("{cell:^width$}"),
        }
    }
}

#[derive(Debug)]
struct Table {
    header: Vec<String>,
    alignments: Vec<Alignment>,
    rows: Vec<Vec<String>>,
}

impl Table {
    fn render(&self) -> Option<String> {
        let cells = || self.header.iter().chain(self.rows.iter().flatten());

        if self.header.len() > COLUMN_LIMIT || cells().any(|cell| cell.contains(FENCE)) {
            return None;
        }

        let widths: Vec<usize> = (0..self.header.len())
            .map(|column| {
                std::iter::once(&self.header)
                    .chain(&self.rows)
                    .filter_map(|row| row.get(column))
                    .map(|cell| cell.chars().count())
                    .max()
                    .unwrap_or(0)
            })
            .collect();
        let line_length = widths.iter().map(|width| width + 3).sum::<usize>() + 1;

        if line_length.saturating_mul(self.rows.len() + 2) > CONTENT_LIMIT {
            return None;
        }

        let line = |row: &[String]| {
            let padded: Vec<String> = widths
                .iter()
                .zip(&self.alignments)
                .enumerate()
                .map(|(column, (width, alignment))| {
                    alignment.pad(row.get(column).map_or("", String::as_str), *width)
                })
                .collect();

            format!("| {} |", padded.join(" | "))
        };
        let dashes: Vec<String> = widths.iter().map(|width| "-".repeat(width + 2)).collect();

        let mut lines = vec![line(&self.header), format!("|{}|", dashes.join("|"))];

        lines.extend(self.rows.iter().map(|row| line(row)));

        Some(markdown::code_block("", &lines.join("\n")))
    }
}

fn code_spans(content: &str) -> Vec<Range<usize>> {
    let mut spans = Vec::new();
    let mut at = 0;

    while let Some(found) = content[at..].find(['`', '\\']) {
        at += found;

        let rest = &content[at..];

        if let Some(escaped) = rest.strip_prefix('\\') {
            at += 1 + escaped.chars().next().map_or(0, char::len_utf8);
        } else if let Some(length) = prose::code_length(rest) {
            spans.push(at..at + length);
            at += length;
        } else {
            at += rest.len() - rest.trim_start_matches('`').len();
        }
    }

    spans
}

fn cells_of(content: &str, line: Range<usize>, code: &[Range<usize>]) -> Option<Vec<String>> {
    let text = &content[line.clone()];
    let trimmed = text.trim_start();

    let crosses_code = code.iter().any(|span| {
        span.start < line.end
            && span.end > line.start
            && (span.start < line.start || span.end > line.end)
    });
    let quoted = QUOTES.iter().any(|quote| trimmed.starts_with(quote));

    if crosses_code || quoted {
        return None;
    }

    let mut cells = vec![String::new()];
    let mut characters = text.char_indices().peekable();

    while let Some((offset, character)) = characters.next() {
        let at = line.start + offset;
        let in_code = code.iter().any(|span| span.contains(&at));
        let cell = cells.last_mut()?;

        match character {
            '|' if !in_code => cells.push(String::new()),

            '\\' if !in_code => {
                let escaped = characters.next().map(|(_, next)| next);

                if escaped != Some('|') {
                    cell.push('\\');
                }

                cell.extend(escaped);
            }

            '\t' => cell.push(' '),
            other => cell.push(other),
        }
    }

    if cells.len() == 1 {
        return None;
    }

    for cell in &mut cells {
        *cell = cell.trim().to_owned();
    }

    if trimmed.starts_with('|') {
        cells.remove(0);
    }

    if cells.len() > 1 && cells.last().is_some_and(String::is_empty) {
        cells.pop();
    }

    Some(cells)
}

fn lines_of(content: &str) -> Vec<Range<usize>> {
    content
        .split('\n')
        .scan(0, |start, line| {
            let range = *start..*start + line.len();

            *start = range.end + 1;

            Some(range)
        })
        .collect()
}

fn table_at(content: &str, lines: &[Range<usize>], code: &[Range<usize>]) -> Option<Table> {
    let [header, delimiter, rest @ ..] = lines else {
        return None;
    };

    let header = cells_of(content, header.clone(), code)?;
    let alignments = cells_of(content, delimiter.clone(), code)?
        .iter()
        .map(|cell| Alignment::of(cell))
        .collect::<Option<Vec<_>>>()?;

    if header.is_empty() || header.len() != alignments.len() {
        return None;
    }

    let rows = rest
        .iter()
        .map_while(|line| cells_of(content, line.clone(), code))
        .collect();

    Some(Table {
        header,
        alignments,
        rows,
    })
}

fn rewritten(content: &str) -> Option<String> {
    if !content.contains('|') || !content.contains('-') {
        return None;
    }

    let code = code_spans(content);
    let lines = lines_of(content);

    let mut output = String::new();
    let mut copied = 0;
    let mut at = 0;

    while at < lines.len() {
        let Some(table) = table_at(content, &lines[at..], &code) else {
            at += 1;
            continue;
        };

        let after = at + 2 + table.rows.len();

        if let Some(block) = table.render() {
            output.push_str(&content[copied..lines[at].start]);
            output.push_str(&block);
            copied = lines[after - 1].end;
        }

        at = after;
    }

    if copied == 0 {
        return None;
    }

    output.push_str(&content[copied..]);

    (output.chars().count() <= CONTENT_LIMIT).then_some(output)
}

fn format_message(session: &Session, message: &mut Value) {
    let is_own = |body: &Value| carriers::author_of(body).map(|author| session.is_self(author));
    let outer = is_own(message);

    carriers::each_body(message, &mut |body| {
        if is_own(body).or(outer) != Some(false) {
            return;
        }

        if let Some(content) = body.get("content").and_then(Value::as_str)
            && let Some(formatted) = rewritten(content)
        {
            body["content"] = Value::from(formatted);
        }
    });
}

pub struct MarkdownTables;

impl Plugin for MarkdownTables {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn wants_dispatch(&self, name: &str) -> bool {
        carriers::is_message_event(name)
    }

    fn on_dispatch(&mut self, context: HookContext<'_>, event: &mut Dispatch) -> DispatchFlow {
        format_message(context.session, &mut event.data);

        DispatchFlow::Forward
    }

    fn wants_response(&self, head: &RequestHead) -> bool {
        routes::is_message_list(head)
    }

    fn on_response(
        &mut self,
        context: HookContext<'_>,
        _head: &RequestHead,
        response: &mut RestResponse,
    ) {
        for message in carriers::page_messages(response) {
            format_message(context.session, message);
        }
    }
}

#[cfg(test)]
mod tests {
    use http::Method;
    use serde_json::json;

    use super::*;
    use crate::testing::{context, head};

    const TABLE: &str = "| a | b |\n|---|---|\n| 1 | 2 |";
    const BLOCK: &str = "```\n| a | b |\n|---|---|\n| 1 | 2 |\n```";

    fn me() -> Session {
        let mut session = Session::default();

        session.observe(&Dispatch::new(
            "READY",
            Some(1),
            json!({ "user": { "id": "7" } }),
        ));

        session
    }

    fn by(author: &str, content: &str) -> Value {
        json!({ "author": { "id": author }, "content": content })
    }

    fn received(session: &Session, data: Value) -> Value {
        let mut event = Dispatch::new("MESSAGE_CREATE", Some(1), data);

        MarkdownTables.on_dispatch(context(session), &mut event);

        event.data
    }

    #[test]
    fn columns_are_padded_and_aligned() {
        let typed =
            "| left | right | mid |\n|:--|--:|:-:|\n| a | 1 | x |\n| longer | 12345 | wider! |";

        assert_eq!(
            rewritten(typed).unwrap(),
            "```\n\
             | left   | right |  mid   |\n\
             |--------|-------|--------|\n\
             | a      |     1 |   x    |\n\
             | longer | 12345 | wider! |\n\
             ```"
        );
    }

    #[test]
    fn missing_cells_are_empty_and_extra_cells_are_dropped() {
        assert_eq!(
            rewritten("a|b\n-|-\n1|\n1|2|3").unwrap(),
            "```\n| a | b |\n|---|---|\n| 1 |   |\n| 1 | 2 |\n```"
        );
    }

    #[test]
    fn escaped_pipes_are_literal_and_code_keeps_its_own() {
        assert_eq!(
            rewritten("| x \\| y | `a\\|b|c` |\n|---|---|").unwrap(),
            "```\n| x | y | `a\\|b|c` |\n|-------|----------|\n```"
        );
    }

    #[test]
    fn outer_pipes_are_optional() {
        assert_eq!(rewritten("a | b\n--|--\n1 | 2").unwrap(), BLOCK);
        assert_eq!(rewritten("| a |\n|---|").unwrap(), "```\n| a |\n|---|\n```");
    }

    #[test]
    fn text_around_tables_is_kept() {
        let typed = format!("before\n\n{TABLE}\nbetween\n{TABLE}\n\nafter");

        assert_eq!(
            rewritten(&typed).unwrap(),
            format!("before\n\n{BLOCK}\nbetween\n{BLOCK}\n\nafter")
        );
    }

    #[test]
    fn text_that_only_looks_like_a_table_is_left() {
        for typed in [
            "a | b",
            "a | b\nc | d",
            "a | b\n|---|",
            "title\n---",
            "title\n|---|",
            "|a|b|\n|--|x|",
            "||spoiler||\n---",
            "a \\| b\n--\\|--",
            "> a | b\n> --|--",
        ] {
            assert_eq!(rewritten(typed), None, "{typed}");
        }
    }

    #[test]
    fn tables_in_code_are_left() {
        for typed in [
            format!("```\n{TABLE}\n```"),
            format!("```md\ntext\n{TABLE}\ntext\n```"),
            format!("```\n{TABLE}"),
            format!("`code\n{TABLE}\ncode`"),
        ] {
            assert_eq!(rewritten(&typed), None, "{typed}");
        }

        assert_eq!(
            rewritten(&format!("```\n{TABLE}\n```\n{TABLE}")).unwrap(),
            format!("```\n{TABLE}\n```\n{BLOCK}")
        );
        assert_eq!(
            rewritten(&format!("\\`\n{TABLE}\n`")).unwrap(),
            format!("\\`\n{BLOCK}\n`")
        );
    }

    #[test]
    fn tables_that_cannot_be_shown_are_left() {
        let wide = format!("{}|\n{}|", "|a".repeat(21), "|-".repeat(21));
        let long = format!("|a|\n|-|\n|{}|{}", "x".repeat(1500), "\n|y|".repeat(3));
        let padded = format!("{}\n{TABLE}", "x".repeat(3990));

        assert_eq!(rewritten(&wide), None);
        assert_eq!(rewritten("| ```x``` |\n|---|"), None);
        assert_eq!(rewritten(&long), None);
        assert_eq!(rewritten(&padded), None);
    }

    #[test]
    fn rewriting_twice_changes_nothing() {
        let once = rewritten(&format!("see\n{TABLE}\n`x | y`")).unwrap();

        assert_eq!(rewritten(&once), None);
    }

    #[test]
    fn own_messages_are_left_alone() {
        let session = me();

        let mine = received(&session, by("7", TABLE));
        let theirs = received(&session, by("8", TABLE));
        let unsigned = received(&session, json!({ "content": TABLE }));

        assert_eq!(mine["content"], json!(TABLE));
        assert_eq!(theirs["content"], json!(BLOCK));
        assert_eq!(unsigned["content"], json!(TABLE));
    }

    #[test]
    fn replied_to_and_forwarded_bodies_are_formatted() {
        let session = me();
        let mut data = by("7", TABLE);

        data["referenced_message"] = by("8", TABLE);

        let mut forward = by("8", "");

        forward["message_snapshots"] = json!([{ "message": { "content": TABLE } }]);

        let reply = received(&session, data);
        let forwarded = received(&session, forward);

        assert_eq!(reply["content"], json!(TABLE));
        assert_eq!(reply["referenced_message"]["content"], json!(BLOCK));
        assert_eq!(
            forwarded["message_snapshots"][0]["message"]["content"],
            json!(BLOCK)
        );
    }

    #[test]
    fn loaded_pages_are_formatted() {
        let session = me();
        let listing = head(Method::GET, "/api/v9/channels/5/messages");
        let mut response = RestResponse {
            status: 200,
            body: Some(json!([by("8", TABLE), by("7", TABLE)])),
        };

        assert!(MarkdownTables.wants_response(&listing));
        assert!(MarkdownTables.wants_dispatch("MESSAGE_UPDATE"));

        MarkdownTables.on_response(context(&session), &listing, &mut response);

        let page = response.body.unwrap();

        assert_eq!(page[0]["content"], json!(BLOCK));
        assert_eq!(page[1]["content"], json!(TABLE));
    }
}
