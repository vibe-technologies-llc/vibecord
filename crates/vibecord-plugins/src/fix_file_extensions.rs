use serde_json::Value;
use vibecord_plugin_api::{HookContext, Plugin, PluginMeta, RequestFlow, RequestHead, RestRequest};

use crate::{file_names, routes};

static META: PluginMeta = PluginMeta {
    id: "fix-file-extensions",
    name: "Fix File Extensions",
    description: "Renames uploads with extensions Discord does not show inline to ones it does, \
                  such as .mkv to .mp4 and .bmp to .jpg.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[],
    chat_commands: &[],
    settings: &[],
};

pub struct FixFileExtensions;

impl Plugin for FixFileExtensions {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn wants_request(&self, head: &RequestHead) -> bool {
        routes::is_attachment_upload(head) || routes::is_message_send(head)
    }

    fn on_request(&mut self, _context: HookContext<'_>, request: &mut RestRequest) -> RequestFlow {
        let list = if routes::is_attachment_upload(&request.head) {
            "files"
        } else {
            "attachments"
        };
        let files = request
            .body
            .as_mut()
            .and_then(|body| body.get_mut(list))
            .and_then(Value::as_array_mut);

        for file in files.into_iter().flatten() {
            if let Some(Value::String(filename)) = file.get_mut("filename")
                && let Some(renamed) = file_names::playable(filename)
            {
                *filename = renamed;
            }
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
    use crate::{
        AnonymiseFileNames,
        testing::{context, request},
    };

    fn run(plugin: &mut impl Plugin, path: &str, body: Value) -> Value {
        let session = Session::default();
        let mut sent = request(Method::POST, path, body);

        plugin.on_request(context(&session), &mut sent);

        sent.body.unwrap()
    }

    #[test]
    fn the_upload_and_the_send_get_the_same_name() {
        let upload = run(
            &mut FixFileExtensions,
            "/api/v9/channels/1/attachments",
            json!({ "files": [{ "filename": "clip.mkv" }, { "filename": "notes.txt" }] }),
        );
        let send = run(
            &mut FixFileExtensions,
            "/api/v9/channels/1/messages",
            json!({ "attachments": [{ "filename": "clip.mkv", "uploaded_filename": "a/clip.mp4" }] }),
        );

        assert_eq!(upload["files"][0]["filename"], json!("clip.mp4"));
        assert_eq!(upload["files"][1]["filename"], json!("notes.txt"));
        assert_eq!(send["attachments"][0]["filename"], json!("clip.mp4"));
        assert_eq!(
            send["attachments"][0]["uploaded_filename"],
            json!("a/clip.mp4")
        );
    }

    #[test]
    fn anonymised_uploads_are_still_matched() {
        let mut anonymise = AnonymiseFileNames::default();
        let mut fix = FixFileExtensions;
        let files = "/api/v9/channels/1/attachments";

        let first = run(
            &mut anonymise,
            files,
            json!({ "files": [{ "filename": "clip.mkv", "file_size": 4 }] }),
        );
        let upload = run(&mut fix, files, first);
        let stored = upload["files"][0]["filename"].as_str().unwrap().to_owned();

        let messages = "/api/v9/channels/1/messages";
        let first = run(
            &mut anonymise,
            messages,
            json!({ "attachments": [{ "filename": "clip.mkv", "uploaded_filename": format!("a/{stored}") }] }),
        );

        let send = run(&mut fix, messages, first);

        assert!(stored.ends_with(".mp4") && !stored.contains("clip"));
        assert_eq!(send["attachments"][0]["filename"], json!(stored));
    }

    #[test]
    fn a_body_of_another_shape_is_left_alone() {
        for body in [
            json!(null),
            json!({ "attachments": 3 }),
            json!({ "attachments": [1] }),
        ] {
            assert_eq!(
                run(
                    &mut FixFileExtensions,
                    "/api/v9/channels/1/messages",
                    body.clone()
                ),
                body
            );
        }
    }
}
