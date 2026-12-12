use std::{
    collections::VecDeque,
    time::{SystemTime, UNIX_EPOCH},
};

use serde_json::Value;
use vibecord_plugin_api::{
    HookContext, Plugin, PluginMeta, PluginSettings, RequestFlow, RequestHead, RestRequest,
    SettingKind, SettingSpec,
};

use crate::routes;

const SPOILER_PREFIX: &str = "SPOILER_";
const ISSUED_CAPACITY: usize = 64;

static META: PluginMeta = PluginMeta {
    id: "anonymise-file-names",
    name: "Anonymise File Names",
    description: "Replaces the names of files you upload with random or timestamp names.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[],
    chat_commands: &[],
    settings: &[
        SettingSpec {
            key: "method",
            description: "How new names are made.",
            kind: SettingKind::Choice {
                default: "random",
                options: &["random", "timestamp"],
            },
        },
        SettingSpec {
            key: "random_length",
            description: "Length of random names.",
            kind: SettingKind::Integer {
                default: 7,
                min: 1,
                max: 64,
            },
        },
    ],
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Method {
    Random { length: usize },
    Timestamp,
}

pub struct AnonymiseFileNames {
    method: Method,
    issued: VecDeque<String>,
}

impl Default for AnonymiseFileNames {
    fn default() -> Self {
        Self {
            method: Method::Random { length: 7 },
            issued: VecDeque::with_capacity(ISSUED_CAPACITY),
        }
    }
}

impl AnonymiseFileNames {
    fn stem(&self) -> String {
        match self.method {
            Method::Random { length } => (0..length).map(|_| fastrand::alphanumeric()).collect(),
            Method::Timestamp => SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|elapsed| elapsed.as_millis())
                .unwrap_or_default()
                .to_string(),
        }
    }

    fn anonymise(&self, original: &str) -> String {
        let spoiler = original.starts_with(SPOILER_PREFIX);
        let extension = original
            .rsplit_once('.')
            .map(|(_, extension)| extension)
            .filter(|extension| {
                !extension.is_empty()
                    && extension.len() <= 16
                    && extension.bytes().all(|byte| byte.is_ascii_alphanumeric())
            });

        let mut name = String::new();

        if spoiler {
            name.push_str(SPOILER_PREFIX);
        }

        name.push_str(&self.stem());

        if let Some(extension) = extension {
            name.push('.');
            name.push_str(extension);
        }

        name
    }

    fn issue(&mut self, original: &str) -> String {
        let name = self.anonymise(original);

        if self.issued.len() == ISSUED_CAPACITY {
            self.issued.pop_front();
        }

        self.issued.push_back(name.clone());

        name
    }

    fn issued_name_of(&self, uploaded_filename: &str) -> Option<&str> {
        let stored = uploaded_filename
            .rsplit_once('/')
            .map_or(uploaded_filename, |(_, name)| name);

        self.issued
            .iter()
            .map(String::as_str)
            .find(|issued| *issued == stored)
    }

    fn rename_uploads(&mut self, body: &mut Value) {
        let files = body.get_mut("files").and_then(Value::as_array_mut);

        for file in files.into_iter().flatten() {
            if let Some(Value::String(filename)) = file.get_mut("filename") {
                *filename = self.issue(filename);
            }
        }
    }

    fn rename_attachments(&self, body: &mut Value) {
        let attachments = body.get_mut("attachments").and_then(Value::as_array_mut);

        for attachment in attachments.into_iter().flatten() {
            let issued = attachment
                .get("uploaded_filename")
                .and_then(Value::as_str)
                .and_then(|uploaded| self.issued_name_of(uploaded))
                .map(str::to_owned);

            if let Some(Value::String(filename)) = attachment.get_mut("filename") {
                *filename = issued.unwrap_or_else(|| self.anonymise(filename));
            }
        }
    }
}

impl Plugin for AnonymiseFileNames {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn configure(&mut self, settings: &PluginSettings) {
        self.method = match settings.text("method") {
            "timestamp" => Method::Timestamp,
            _ => Method::Random {
                length: usize::try_from(settings.integer("random_length")).unwrap_or(7),
            },
        };
    }

    fn wants_request(&self, head: &RequestHead) -> bool {
        routes::is_attachment_upload(head) || routes::is_message_send(head)
    }

    fn on_request(&mut self, _context: HookContext<'_>, request: &mut RestRequest) -> RequestFlow {
        let Some(body) = request.body.as_mut() else {
            return RequestFlow::Forward;
        };

        if routes::is_attachment_upload(&request.head) {
            self.rename_uploads(body);
        } else {
            self.rename_attachments(body);
        }

        RequestFlow::Forward
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use vibecord_plugin_api::Session;

    use super::*;
    use crate::testing::{configured, context, head, request};

    #[test]
    fn keeps_extension_and_spoiler_prefix() {
        let plugin = configured(
            AnonymiseFileNames::default(),
            json!({ "random_length": 10 }),
        );

        let plain = plugin.anonymise("holiday photo.final.PNG");
        let spoiler = plugin.anonymise("SPOILER_ending.mp4");
        let bare = plugin.anonymise("Makefile");

        assert_eq!(plain.len(), 14);
        assert!(plain.ends_with(".PNG"));
        assert!(spoiler.starts_with("SPOILER_") && spoiler.ends_with(".mp4"));
        assert_eq!(bare.len(), 10);
    }

    #[test]
    fn rewrites_message_attachment_names() {
        let session = Session::default();
        let mut plugin = configured(
            AnonymiseFileNames::default(),
            json!({ "method": "timestamp" }),
        );
        let mut send = request(
            http::Method::POST,
            "/api/v9/channels/1/messages",
            json!({ "attachments": [{ "id": "0", "filename": "me.jpg", "uploaded_filename": "abc/me.jpg" }] }),
        );

        plugin.on_request(context(&session), &mut send);

        let body = send.body.unwrap();
        let filename = body["attachments"][0]["filename"].as_str().unwrap();

        assert!(filename.ends_with(".jpg") && filename != "me.jpg");
        assert_eq!(
            body["attachments"][0]["uploaded_filename"],
            json!("abc/me.jpg")
        );
    }

    #[test]
    fn upload_url_flow_sends_one_name_for_both_requests() {
        let session = Session::default();
        let mut plugin = AnonymiseFileNames::default();
        let mut upload = request(
            http::Method::POST,
            "/api/v9/channels/1/attachments",
            json!({ "files": [
                { "id": "0", "filename": "SPOILER_passport.png", "file_size": 10, "is_clip": false },
                { "id": "1", "filename": "notes.txt", "file_size": 3 }
            ] }),
        );

        plugin.on_request(context(&session), &mut upload);

        let upload = upload.body.unwrap();
        let spoiler = upload["files"][0]["filename"].as_str().unwrap().to_owned();
        let notes = upload["files"][1]["filename"].as_str().unwrap().to_owned();

        assert!(spoiler.starts_with("SPOILER_") && spoiler.ends_with(".png"));
        assert!(!spoiler.contains("passport"));
        assert!(notes.ends_with(".txt") && notes != "notes.txt");

        let mut send = request(
            http::Method::POST,
            "/api/v9/channels/1/messages",
            json!({ "content": "", "attachments": [
                { "id": "0", "filename": "SPOILER_passport.png", "uploaded_filename": format!("4f0c/{spoiler}") },
                { "id": "1", "filename": "notes.txt", "uploaded_filename": format!("9a1e/{notes}") }
            ] }),
        );

        plugin.on_request(context(&session), &mut send);

        let send = send.body.unwrap();

        assert_eq!(send["attachments"][0]["filename"], json!(spoiler));
        assert_eq!(send["attachments"][1]["filename"], json!(notes));
    }

    #[test]
    fn upload_requests_are_hooked_and_other_channel_routes_are_not() {
        let plugin = AnonymiseFileNames::default();

        assert!(plugin.wants_request(&head(http::Method::POST, "/api/v9/channels/1/attachments")));
        assert!(plugin.wants_request(&head(http::Method::POST, "/api/v9/channels/1/messages")));
        assert!(!plugin.wants_request(&head(
            http::Method::DELETE,
            "/api/v9/channels/1/attachments"
        )));
        assert!(!plugin.wants_request(&head(http::Method::POST, "/api/v9/channels/1/typing")));
    }
}
