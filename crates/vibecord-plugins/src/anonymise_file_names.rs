use std::collections::VecDeque;

use jiff::{ZonedDateTime, tz::TimeZone};
use serde::Deserialize;
use serde_json::{Value, json};
use vibecord_control::known::anonymise_file_names;
use vibecord_plugin_api::{
    Condition, ControlRefusal, HookContext, Plugin, PluginMeta, PluginSettings, RequestFlow,
    RequestHead, RestRequest, SettingSpec, Timestamp,
};

use crate::{file_names, routes};

const SPOILER_PREFIX: &str = "SPOILER_";
const UPLOAD_CAPACITY: usize = 64;
const MARK_CAPACITY: usize = 64;
const MARK_LIFETIME_MILLIS: i64 = 30 * 60 * 1000;
const FALLBACK_NAME: &str = "file";

static META: PluginMeta = PluginMeta {
    id: anonymise_file_names::ID,
    name: "Anonymise File Names",
    description: "Replaces the names of files you upload with random, timestamp or fixed names. A switch \
                  beside each file in the message box keeps that file's own name, or with \
                  anonymise_by_default off anonymises just the files switched on.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[],
    chat_commands: &[],
    settings: &[
        SettingSpec::choice(
            "method",
            "How new names are made.",
            "random",
            &[
                ("random", "Random"),
                ("timestamp", "Timestamp"),
                ("consistent", "Always the same"),
            ],
        ),
        SettingSpec::integer("random_length", "Length of random names.", 7, 1, 64),
        SettingSpec::bool(
            anonymise_file_names::BY_DEFAULT,
            "Anonymise every file unless it is switched off in the message box; \
                          when off, only the files switched on there are anonymised.",
            true,
        ),
        SettingSpec::text(
            "fixed_name",
            "The name every file gets, without its extension.",
            FALLBACK_NAME,
        )
        .requires(&[Condition::Is("method", "consistent")]),
        SettingSpec::text(
            "date_format",
            "How timestamp names are written, in local time, with YYYY MM DD HH mm ss; empty \
             for milliseconds since 1970.",
            "",
        )
        .requires(&[Condition::Is("method", "timestamp")]),
        SettingSpec::bool(
            "spoiler_all",
            "Mark every file you upload as a spoiler.",
            false,
        ),
    ],
};

#[derive(Clone, Debug, PartialEq, Eq)]
enum Method {
    Random { length: usize },
    Timestamp { format: String },
    Consistent { name: String },
}

fn safe_name(name: &str) -> Option<String> {
    let safe: String = name
        .trim()
        .chars()
        .map(|character| match character {
            '-' | '_' | '.' => character,
            _ if character.is_ascii_alphanumeric() => character,
            _ => '_',
        })
        .collect();
    let safe = safe.trim_start_matches('.');

    (!safe.is_empty()).then(|| safe.to_owned())
}

fn dated(format: &str, moment: &ZonedDateTime) -> String {
    let tokens = [
        ("YYYY", format!("{:04}", moment.year())),
        ("MM", format!("{:02}", moment.month())),
        ("DD", format!("{:02}", moment.day())),
        ("HH", format!("{:02}", moment.hour())),
        ("mm", format!("{:02}", moment.minute())),
        ("ss", format!("{:02}", moment.second())),
    ];
    let mut written = String::new();
    let mut rest = format;

    while let Some(next) = rest.chars().next() {
        match tokens.iter().find(|(token, _)| rest.starts_with(token)) {
            Some((token, value)) => {
                written.push_str(value);
                rest = &rest[token.len()..];
            }

            None => {
                written.push(next);
                rest = &rest[next.len_utf8()..];
            }
        }
    }

    written
}

fn add_spoiler(filename: &mut String) {
    if !filename.starts_with(SPOILER_PREFIX) {
        filename.insert_str(0, SPOILER_PREFIX);
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
struct FileKey {
    filename: String,
    file_size: u64,
}

#[derive(Debug, Deserialize)]
struct FileInput {
    #[serde(flatten)]
    file: FileKey,
    anonymise: Option<bool>,
}

#[derive(Clone, Debug)]
struct Mark {
    file: FileKey,
    anonymise: bool,
    at: Timestamp,
}

#[derive(Clone, Debug)]
struct Upload {
    stored: String,
    file: Option<FileKey>,
    issued: bool,
    at: Timestamp,
}

pub struct AnonymiseFileNames {
    method: Method,
    by_default: bool,
    spoiler_all: bool,
    zone: TimeZone,
    marks: Vec<Mark>,
    uploads: VecDeque<Upload>,
}

impl Default for AnonymiseFileNames {
    fn default() -> Self {
        Self {
            method: Method::Random { length: 7 },
            by_default: true,
            spoiler_all: false,
            zone: TimeZone::system(),
            marks: Vec::new(),
            uploads: VecDeque::with_capacity(UPLOAD_CAPACITY),
        }
    }
}

fn alive(at: Timestamp, now: Timestamp) -> bool {
    now.unix_millis.saturating_sub(at.unix_millis) < MARK_LIFETIME_MILLIS
}

fn stored_name(uploaded_filename: &str) -> &str {
    uploaded_filename
        .rsplit_once('/')
        .map_or(uploaded_filename, |(_, name)| name)
}

impl AnonymiseFileNames {
    fn timestamp_stem(&self, format: &str, now: Timestamp) -> String {
        let written = jiff::Timestamp::from_millisecond(now.unix_millis)
            .ok()
            .filter(|_| !format.is_empty())
            .and_then(|moment| {
                safe_name(&dated(format, &moment.to_zoned_datetime(self.zone.clone())))
            });

        written.unwrap_or_else(|| now.unix_millis.to_string())
    }

    fn stem(&self, now: Timestamp) -> String {
        match &self.method {
            Method::Random { length } => (0..*length).map(|_| fastrand::alphanumeric()).collect(),
            Method::Timestamp { format } => self.timestamp_stem(format, now),
            Method::Consistent { name } => name.clone(),
        }
    }

    fn anonymise(&self, original: &str, now: Timestamp) -> String {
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

        name.push_str(&self.stem(now));

        if let Some(extension) = extension {
            name.push('.');
            name.push_str(extension);
        }

        name
    }

    fn forget_expired(&mut self, now: Timestamp) {
        self.marks.retain(|mark| alive(mark.at, now));
        self.uploads.retain(|upload| alive(upload.at, now));
    }

    fn marked(&self, file: &FileKey) -> Option<bool> {
        self.marks
            .iter()
            .find(|mark| mark.file == *file)
            .map(|mark| mark.anonymise)
    }

    fn anonymises(&self, file: &FileKey) -> bool {
        self.marked(file).unwrap_or(self.by_default)
    }

    fn mark(&mut self, file: FileKey, anonymise: bool, now: Timestamp) {
        self.marks.retain(|mark| mark.file != file);

        if anonymise == self.by_default {
            return;
        }

        if self.marks.len() == MARK_CAPACITY {
            self.marks.remove(0);
        }

        self.marks.push(Mark {
            file,
            anonymise,
            at: now,
        });
    }

    fn remember(&mut self, upload: Upload) {
        if self.uploads.len() == UPLOAD_CAPACITY {
            self.uploads.pop_front();
        }

        self.uploads.push_back(upload);
    }

    fn take_upload(&mut self, filename: &str, stored: Option<&str>) -> Option<Upload> {
        let named = |upload: &Upload| {
            upload
                .file
                .as_ref()
                .is_some_and(|file| file.filename == filename)
        };
        let went_up_as = |upload: &Upload| {
            stored.is_some_and(|stored| file_names::same_upload(stored, &upload.stored))
        };

        let found = self
            .uploads
            .iter()
            .position(|upload| went_up_as(upload) && named(upload))
            .or_else(|| {
                self.uploads
                    .iter()
                    .position(|upload| went_up_as(upload) || (!upload.issued && named(upload)))
            })?;

        self.uploads.remove(found)
    }

    fn rename_uploads(&mut self, body: &mut Value, now: Timestamp) {
        let files = body.get_mut("files").and_then(Value::as_array_mut);
        let mut uploads = Vec::new();

        for file in files.into_iter().flatten() {
            let file_size = file.get("file_size").and_then(Value::as_u64);

            let Some(Value::String(filename)) = file.get_mut("filename") else {
                continue;
            };

            let key = file_size.map(|file_size| FileKey {
                filename: filename.clone(),
                file_size,
            });
            let issued = key
                .as_ref()
                .map_or(self.by_default, |key| self.anonymises(key));

            if issued {
                *filename = self.anonymise(filename, now);
            }

            if self.spoiler_all {
                add_spoiler(filename);
            }

            uploads.push(Upload {
                stored: filename.clone(),
                file: key,
                issued,
                at: now,
            });
        }

        for upload in uploads {
            self.remember(upload);
        }
    }

    fn rename_attachments(&mut self, body: &mut Value, now: Timestamp) {
        let attachments = body.get_mut("attachments").and_then(Value::as_array_mut);
        let mut used = Vec::new();

        for attachment in attachments.into_iter().flatten() {
            let uploaded = attachment
                .get("uploaded_filename")
                .and_then(Value::as_str)
                .map(str::to_owned);

            let Some(Value::String(filename)) = attachment.get_mut("filename") else {
                continue;
            };

            let upload = self.take_upload(filename, uploaded.as_deref().map(stored_name));
            let anonymise = match &upload {
                Some(Upload {
                    file: Some(file), ..
                }) => self.anonymises(file),
                Some(upload) => upload.issued,
                None => self.by_default,
            };

            if anonymise {
                *filename = match &upload {
                    Some(upload) if upload.issued => upload.stored.clone(),
                    _ => self.anonymise(filename, now),
                };
            }

            if self.spoiler_all {
                add_spoiler(filename);
            }

            used.extend(upload.and_then(|upload| upload.file));
        }

        self.marks.retain(|mark| !used.contains(&mark.file));
    }

    fn marks_answer(&self, now: Timestamp) -> Value {
        let files: Vec<Value> = self
            .marks
            .iter()
            .filter(|mark| alive(mark.at, now))
            .map(|mark| {
                json!({
                    "filename": mark.file.filename,
                    "file_size": mark.file.file_size,
                    "anonymise": mark.anonymise,
                })
            })
            .collect();

        json!({ anonymise_file_names::BY_DEFAULT: self.by_default, "files": files })
    }
}

impl Plugin for AnonymiseFileNames {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn configure(&mut self, settings: &PluginSettings) {
        self.method = match settings.text("method") {
            "timestamp" => Method::Timestamp {
                format: settings.text("date_format").trim().to_owned(),
            },
            "consistent" => Method::Consistent {
                name: safe_name(settings.text("fixed_name"))
                    .unwrap_or_else(|| FALLBACK_NAME.to_owned()),
            },
            _ => Method::Random {
                length: usize::try_from(settings.integer("random_length")).unwrap_or(7),
            },
        };

        let by_default = settings.bool(anonymise_file_names::BY_DEFAULT);

        if by_default != self.by_default {
            self.marks.clear();
        }

        self.by_default = by_default;
        self.spoiler_all = settings.bool("spoiler_all");
    }

    fn wants_request(&self, head: &RequestHead) -> bool {
        routes::is_attachment_upload(head) || routes::is_message_send(head)
    }

    fn on_request(&mut self, context: HookContext<'_>, request: &mut RestRequest) -> RequestFlow {
        self.forget_expired(context.now);

        let Some(body) = request.body.as_mut() else {
            return RequestFlow::Forward;
        };

        if routes::is_attachment_upload(&request.head) {
            self.rename_uploads(body, context.now);
        } else {
            self.rename_attachments(body, context.now);
        }

        RequestFlow::Forward
    }

    fn on_control(
        &mut self,
        context: HookContext<'_>,
        name: &str,
        input: &Value,
    ) -> Result<Value, ControlRefusal> {
        match name {
            anonymise_file_names::MARKS => return Ok(self.marks_answer(context.now)),
            anonymise_file_names::FILE => {}
            _ => return Err(ControlRefusal::UnknownControl),
        }

        let FileInput { file, anonymise } =
            FileInput::deserialize(input).map_err(|_| ControlRefusal::InvalidInput)?;

        self.forget_expired(context.now);

        if let Some(anonymise) = anonymise {
            self.mark(file.clone(), anonymise, context.now);
        }

        Ok(json!({
            "filename": file.filename,
            "file_size": file.file_size,
            "anonymise": self.anonymises(&file),
        }))
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use vibecord_plugin_api::Session;

    use super::*;
    use crate::testing::{NOW, configured, context, head, request};

    fn upload(files: Value) -> RestRequest {
        request(
            http::Method::POST,
            "/api/v9/channels/1/attachments",
            json!({ "files": files }),
        )
    }

    fn send(attachments: Value) -> RestRequest {
        request(
            http::Method::POST,
            "/api/v9/channels/1/messages",
            json!({ "content": "", "attachments": attachments }),
        )
    }

    fn switch(
        plugin: &mut AnonymiseFileNames,
        session: &Session,
        input: Value,
    ) -> Result<Value, ControlRefusal> {
        plugin.on_control(context(session), anonymise_file_names::FILE, &input)
    }

    fn names(request: RestRequest, list: &str) -> Vec<String> {
        request.body.unwrap()[list]
            .as_array()
            .unwrap()
            .iter()
            .map(|file| file["filename"].as_str().unwrap().to_owned())
            .collect()
    }

    #[test]
    fn keeps_extension_and_spoiler_prefix() {
        let plugin = configured(
            AnonymiseFileNames::default(),
            json!({ "random_length": 10 }),
        );

        let plain = plugin.anonymise("holiday photo.final.PNG", NOW);
        let spoiler = plugin.anonymise("SPOILER_ending.mp4", NOW);
        let bare = plugin.anonymise("Makefile", NOW);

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

    #[test]
    fn a_file_switched_off_keeps_its_name_while_the_others_are_anonymised() {
        let session = Session::default();
        let mut plugin = AnonymiseFileNames::default();

        let answer = switch(
            &mut plugin,
            &session,
            json!({ "filename": "holiday.png", "file_size": 10, "anonymise": false }),
        );
        let mut first = upload(json!([
            { "id": "0", "filename": "holiday.png", "file_size": 10 },
            { "id": "1", "filename": "notes.txt", "file_size": 3 }
        ]));

        plugin.on_request(context(&session), &mut first);

        let uploaded = names(first, "files");

        assert_eq!(answer.unwrap()["anonymise"], json!(false));
        assert_eq!(uploaded[0], "holiday.png");
        assert!(uploaded[1].ends_with(".txt") && uploaded[1] != "notes.txt");

        let mut message = send(json!([
            { "id": "0", "filename": "holiday.png", "uploaded_filename": "4f0c/holiday.png" },
            { "id": "1", "filename": "notes.txt", "uploaded_filename": format!("9a1e/{}", uploaded[1]) }
        ]));

        plugin.on_request(context(&session), &mut message);

        let marks = plugin
            .on_control(context(&session), anonymise_file_names::MARKS, &Value::Null)
            .unwrap();

        assert_eq!(
            names(message, "attachments"),
            ["holiday.png", uploaded[1].as_str()]
        );
        assert_eq!(marks["files"], json!([]));

        let mut again = upload(json!([{ "id": "0", "filename": "holiday.png", "file_size": 10 }]));

        plugin.on_request(context(&session), &mut again);

        assert_ne!(names(again, "files")[0], "holiday.png");
    }

    #[test]
    fn a_file_switched_after_its_upload_keeps_its_name_in_the_send() {
        let session = Session::default();
        let mut plugin = AnonymiseFileNames::default();

        let mut first = upload(json!([
            { "id": "0", "filename": "gradient.png", "file_size": 15545 },
            { "id": "1", "filename": "notes.txt", "file_size": 22 }
        ]));

        plugin.on_request(context(&session), &mut first);

        let uploaded = names(first, "files");

        switch(
            &mut plugin,
            &session,
            json!({ "filename": "notes.txt", "file_size": 22, "anonymise": false }),
        )
        .unwrap();

        let mut message = send(json!([
            { "id": "0", "filename": "gradient.png", "uploaded_filename": format!("1/{}", uploaded[0]) },
            { "id": "1", "filename": "notes.txt", "uploaded_filename": format!("2/{}", uploaded[1]) }
        ]));

        plugin.on_request(context(&session), &mut message);

        assert_ne!(uploaded[1], "notes.txt");
        assert_eq!(
            names(message, "attachments"),
            [uploaded[0].as_str(), "notes.txt"]
        );
    }

    #[test]
    fn a_file_switched_on_after_its_upload_is_anonymised_in_the_send() {
        let session = Session::default();
        let mut plugin = configured(
            AnonymiseFileNames::default(),
            json!({ "anonymise_by_default": false }),
        );

        let mut first = upload(json!([{ "id": "0", "filename": "secret.pdf", "file_size": 2 }]));

        plugin.on_request(context(&session), &mut first);

        switch(
            &mut plugin,
            &session,
            json!({ "filename": "secret.pdf", "file_size": 2, "anonymise": true }),
        )
        .unwrap();

        let mut message = send(json!([
            { "id": "0", "filename": "secret.pdf", "uploaded_filename": "1/secret.pdf" }
        ]));

        plugin.on_request(context(&session), &mut message);

        let sent = names(message, "attachments");

        assert_eq!(names(first, "files"), ["secret.pdf"]);
        assert!(sent[0].ends_with(".pdf") && sent[0] != "secret.pdf");
    }

    #[test]
    fn a_kept_name_is_left_alone_once_on_the_send() {
        let session = Session::default();
        let mut plugin = AnonymiseFileNames::default();

        switch(
            &mut plugin,
            &session,
            json!({ "filename": "a b.png", "file_size": 4, "anonymise": false }),
        )
        .unwrap();

        let mut first = upload(json!([{ "id": "0", "filename": "a b.png", "file_size": 4 }]));

        plugin.on_request(context(&session), &mut first);

        let mut message = send(json!([
            { "id": "0", "filename": "a b.png", "uploaded_filename": "4f0c/a_b.png" }
        ]));
        let mut later = send(json!([{ "id": "0", "filename": "a b.png" }]));

        plugin.on_request(context(&session), &mut message);
        plugin.on_request(context(&session), &mut later);

        assert_eq!(names(message, "attachments"), ["a b.png"]);
        assert_ne!(names(later, "attachments")[0], "a b.png");
    }

    #[test]
    fn a_mark_names_one_file_by_name_and_size_and_expires() {
        let session = Session::default();
        let mut plugin = AnonymiseFileNames::default();
        let later = HookContext {
            session: &session,
            now: Timestamp::from_unix_millis(NOW.unix_millis + MARK_LIFETIME_MILLIS),
        };

        switch(
            &mut plugin,
            &session,
            json!({ "filename": "cat.gif", "file_size": 99, "anonymise": false }),
        )
        .unwrap();

        let mut other_size = upload(json!([{ "id": "0", "filename": "cat.gif", "file_size": 98 }]));
        let mut expired = upload(json!([{ "id": "0", "filename": "cat.gif", "file_size": 99 }]));

        plugin.on_request(context(&session), &mut other_size);
        plugin.on_request(later, &mut expired);

        assert_ne!(names(other_size, "files")[0], "cat.gif");
        assert_ne!(names(expired, "files")[0], "cat.gif");
    }

    #[test]
    fn with_anonymise_by_default_off_only_switched_files_are_renamed() {
        let session = Session::default();
        let mut plugin = configured(
            AnonymiseFileNames::default(),
            json!({ "anonymise_by_default": false }),
        );

        let unmarked = switch(
            &mut plugin,
            &session,
            json!({ "filename": "plain.txt", "file_size": 1 }),
        );
        let marked = switch(
            &mut plugin,
            &session,
            json!({ "filename": "secret.pdf", "file_size": 2, "anonymise": true }),
        );
        let mut first = upload(json!([
            { "id": "0", "filename": "plain.txt", "file_size": 1 },
            { "id": "1", "filename": "secret.pdf", "file_size": 2 }
        ]));

        plugin.on_request(context(&session), &mut first);

        let uploaded = names(first, "files");

        assert_eq!(unmarked.unwrap()["anonymise"], json!(false));
        assert_eq!(marked.unwrap()["anonymise"], json!(true));
        assert_eq!(uploaded[0], "plain.txt");
        assert!(uploaded[1].ends_with(".pdf") && uploaded[1] != "secret.pdf");

        let mut message = send(json!([
            { "id": "0", "filename": "plain.txt", "uploaded_filename": "1/plain.txt" },
            { "id": "1", "filename": "secret.pdf", "uploaded_filename": format!("2/{}", uploaded[1]) },
            { "id": "2", "filename": "direct.png" }
        ]));

        plugin.on_request(context(&session), &mut message);

        assert_eq!(
            names(message, "attachments"),
            ["plain.txt", uploaded[1].as_str(), "direct.png"]
        );
    }

    #[test]
    fn switching_back_to_the_default_forgets_the_mark() {
        let session = Session::default();
        let mut plugin = AnonymiseFileNames::default();

        switch(
            &mut plugin,
            &session,
            json!({ "filename": "x.png", "file_size": 5, "anonymise": false }),
        )
        .unwrap();

        let held = plugin
            .on_control(context(&session), anonymise_file_names::MARKS, &Value::Null)
            .unwrap();

        switch(
            &mut plugin,
            &session,
            json!({ "filename": "x.png", "file_size": 5, "anonymise": true }),
        )
        .unwrap();

        let forgotten = plugin
            .on_control(context(&session), anonymise_file_names::MARKS, &Value::Null)
            .unwrap();

        assert_eq!(
            held,
            json!({
                "anonymise_by_default": true,
                "files": [{ "filename": "x.png", "file_size": 5, "anonymise": false }]
            })
        );
        assert_eq!(forgotten["files"], json!([]));
    }

    #[test]
    fn unknown_controls_and_bad_input_are_refused() {
        let session = Session::default();
        let mut plugin = AnonymiseFileNames::default();

        assert_eq!(
            plugin.on_control(context(&session), "rename", &json!({})),
            Err(ControlRefusal::UnknownControl)
        );
        assert_eq!(
            switch(&mut plugin, &session, json!({ "filename": "a.png" })),
            Err(ControlRefusal::InvalidInput)
        );
        assert_eq!(
            switch(
                &mut plugin,
                &session,
                json!({ "filename": 3, "file_size": 1 })
            ),
            Err(ControlRefusal::InvalidInput)
        );
        assert_eq!(
            plugin.on_control(context(&session), "other", &Value::Null),
            Err(ControlRefusal::UnknownControl)
        );
    }

    fn sent_names(plugin: &mut AnonymiseFileNames, files: &[&str]) -> Vec<String> {
        let session = Session::default();
        let attachments: Vec<Value> = files
            .iter()
            .map(|name| json!({ "filename": name }))
            .collect();
        let mut request = send(json!(attachments));

        plugin.on_request(context(&session), &mut request);

        names(request, "attachments")
    }

    #[test]
    fn a_consistent_name_keeps_extensions_and_survives_an_unsafe_setting() {
        let mut plugin = configured(
            AnonymiseFileNames::default(),
            json!({ "method": "consistent" }),
        );
        let mut custom = configured(
            AnonymiseFileNames::default(),
            json!({ "method": "consistent", "fixed_name": " ../my pic " }),
        );

        assert_eq!(
            sent_names(&mut plugin, &["a.png", "SPOILER_b.mp4"]),
            ["file.png", "SPOILER_file.mp4"]
        );
        assert_eq!(sent_names(&mut custom, &["a.png"]), ["_my_pic.png"]);
    }

    #[test]
    fn two_files_sharing_a_fixed_name_keep_their_own_marks() {
        let session = Session::default();
        let mut plugin = configured(
            AnonymiseFileNames::default(),
            json!({ "method": "consistent" }),
        );
        let mut uploaded = upload(json!([
            { "filename": "a.png", "file_size": 1 },
            { "filename": "b.png", "file_size": 2 }
        ]));

        plugin.on_request(context(&session), &mut uploaded);
        switch(
            &mut plugin,
            &session,
            json!({ "filename": "b.png", "file_size": 2, "anonymise": false }),
        )
        .unwrap();

        let mut sent = send(json!([
            { "filename": "a.png", "uploaded_filename": "x/file.png" },
            { "filename": "b.png", "uploaded_filename": "y/file.png" }
        ]));

        plugin.on_request(context(&session), &mut sent);

        assert_eq!(names(sent, "attachments"), ["file.png", "b.png"]);
    }

    #[test]
    fn timestamp_names_follow_the_pattern_or_count_milliseconds() {
        let mut plain = configured(
            AnonymiseFileNames::default(),
            json!({ "method": "timestamp" }),
        );
        let mut dated = configured(
            AnonymiseFileNames::default(),
            json!({ "method": "timestamp", "date_format": "YYYY-MM-DD HH:mm:ss" }),
        );

        dated.zone = TimeZone::UTC;

        assert_eq!(
            sent_names(&mut plain, &["a.png"]),
            [format!("{}.png", NOW.unix_millis)]
        );
        assert_eq!(
            sent_names(&mut dated, &["a.png"]),
            ["2025-12-10_20_53_20.png"]
        );
    }

    #[test]
    fn spoiler_all_marks_kept_and_renamed_files_alike() {
        let session = Session::default();
        let mut plugin = configured(
            AnonymiseFileNames::default(),
            json!({ "spoiler_all": true, "anonymise_by_default": false }),
        );
        let mut uploaded = upload(json!([{ "filename": "a.png", "file_size": 1 }]));

        plugin.on_request(context(&session), &mut uploaded);

        assert_eq!(names(uploaded, "files"), ["SPOILER_a.png"]);
        assert_eq!(
            sent_names(&mut plugin, &["a.png", "SPOILER_b.png"]),
            ["SPOILER_a.png", "SPOILER_b.png"]
        );
        assert_eq!(
            sent_names(&mut AnonymiseFileNames::default(), &["a.png"])[0].len(),
            "1234567.png".len()
        );
    }
}
