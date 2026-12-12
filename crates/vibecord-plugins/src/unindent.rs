use serde_json::Value;
use vibecord_plugin_api::{HookContext, Plugin, PluginMeta, RequestFlow, RequestHead, RestRequest};

use crate::routes;

const FENCE: &str = "```";
const TAB_WIDTH: usize = 4;

static META: PluginMeta = PluginMeta {
    id: "unindent",
    name: "Unindent",
    description: "Removes the indentation every line of a code block shares from the messages you send, so code pasted from deep inside a file starts at the margin.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[],
    chat_commands: &[],
    settings: &[],
};

fn unindent_block(code: &str) -> String {
    let expanded = code.replace('\t', &" ".repeat(TAB_WIDTH));
    let shared = expanded
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| line.len() - line.trim_start_matches(' ').len())
        .min()
        .unwrap_or(0);

    if shared == 0 {
        return code.to_owned();
    }

    expanded
        .split('\n')
        .map(|line| line.get(shared..).unwrap_or_default())
        .collect::<Vec<_>>()
        .join("\n")
}

fn unindent_text(text: &str) -> Option<String> {
    let mut output = String::with_capacity(text.len());
    let mut rest = text;
    let mut changed = false;

    while let Some(open) = rest.find(FENCE) {
        let after_open = &rest[open + FENCE.len()..];
        let Some(header_end) = after_open.find('\n') else {
            break;
        };

        let body = &after_open[header_end + 1..];
        let Some(close) = body.find(FENCE) else {
            break;
        };

        let code = &body[..close];
        let unindented = unindent_block(code);

        changed |= unindented != code;

        output.push_str(&rest[..open + FENCE.len() + header_end + 1]);
        output.push_str(&unindented);
        output.push_str(FENCE);

        rest = &body[close + FENCE.len()..];
    }

    output.push_str(rest);

    changed.then_some(output)
}

pub struct Unindent;

impl Plugin for Unindent {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn wants_request(&self, head: &RequestHead) -> bool {
        routes::is_message_send(head) || routes::is_message_edit(head)
    }

    fn on_request(&mut self, _context: HookContext<'_>, request: &mut RestRequest) -> RequestFlow {
        let content = request
            .body
            .as_mut()
            .and_then(|body| body.get_mut("content"));

        if let Some(Value::String(text)) = content
            && let Some(unindented) = unindent_text(text)
        {
            *text = unindented;
        }

        RequestFlow::Forward
    }
}

#[cfg(test)]
mod tests {
    use http::Method;
    use serde_json::json;
    use vibecord_plugin_api::Session;

    use super::*;
    use crate::testing::{context, request};

    #[test]
    fn shared_indentation_leaves_each_block() {
        assert_eq!(
            unindent_text("look:\n```rs\n    fn a() {\n        b();\n    }\n```\ndone").as_deref(),
            Some("look:\n```rs\nfn a() {\n    b();\n}\n```\ndone")
        );
        assert_eq!(
            unindent_text("```\n\tx\n\t\ty\n```").as_deref(),
            Some("```\nx\n    y\n```")
        );
    }

    #[test]
    fn blank_lines_and_flush_blocks_are_kept() {
        assert_eq!(
            unindent_text("```\n  a\n\n  b\n```").as_deref(),
            Some("```\na\n\nb\n```")
        );
        assert_eq!(unindent_text("```\na\n  b\n```"), None);
        assert_eq!(unindent_text("```inline```"), None);
        assert_eq!(unindent_text("no code   here"), None);
        assert_eq!(unindent_text("```\n  unclosed"), None);
    }

    #[test]
    fn every_block_of_a_message_is_handled() {
        assert_eq!(
            unindent_text("```\n  a\n```\nand\n```py\n    b\n```").as_deref(),
            Some("```\na\n```\nand\n```py\nb\n```")
        );
    }

    #[test]
    fn outgoing_messages_are_unindented() {
        let session = Session::default();
        let mut send = request(
            Method::POST,
            "/api/v9/channels/1/messages",
            json!({ "content": "```\n    x\n```" }),
        );

        assert!(Unindent.wants_request(&send.head));

        Unindent.on_request(context(&session), &mut send);

        assert_eq!(send.body.unwrap()["content"], json!("```\nx\n```"));
    }
}
