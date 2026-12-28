mod service;
mod sigv4;
#[cfg(test)]
mod tests;

use std::mem;

use http::Method;
use serde_json::{Map, Value, json};
use vibecord_plugin_api::{
    Condition, Effect, Fetch, Fetched, HookContext, Notice, Plugin, PluginMeta, PluginSettings,
    RequestFlow, RequestHead, RestRequest, SettingSpec, SyntheticResponse, TextRule, UPLOAD_PATH,
    UploadError, UploadFlow, UploadRequest, Uploaded,
};

use self::service::Service;
use crate::{bounded::Bounded, encoding, file_names, routes, typed_send};

const SERVICE: &str = "service";
const ADDRESS: &str = "address";
const TOKEN: &str = "token";
const REGION: &str = "region";
const BUCKET: &str = "bucket";
const ACCESS_KEY: &str = "access_key";
const SECRET_KEY: &str = "secret_key";
const USERNAME: &str = "username";
const PASSWORD: &str = "password";
const PUBLIC_URL: &str = "public_url";
const ONLY_OVER_MB: &str = "only_over_mb";
const ZIPLINE: &str = "zipline";
const NEST: &str = "nest";
const S3: &str = "s3";
const WEBDAV: &str = "webdav";

const WITH_ADDRESS: &[Condition] = &[Condition::IsNot(SERVICE, NEST)];
const WITH_TOKEN: &[Condition] = &[
    Condition::IsNot(SERVICE, S3),
    Condition::IsNot(SERVICE, WEBDAV),
];
const WITH_S3: &[Condition] = &[Condition::Is(SERVICE, S3)];
const WITH_WEBDAV: &[Condition] = &[Condition::Is(SERVICE, WEBDAV)];
const WITH_PUBLIC_URL: &[Condition] = &[
    Condition::IsNot(SERVICE, ZIPLINE),
    Condition::IsNot(SERVICE, NEST),
];

const UPLOADED_PREFIX: &str = "vibecord/";
const KEPT_SLOTS: usize = 256;
const KEPT_BATCHES: usize = 32;
const BYTES_PER_MB: u64 = 1024 * 1024;
const RANDOM_BYTES: usize = 16;
const VOICE_MESSAGE_FLAG: u64 = 1 << 13;
const BAD_REQUEST: u16 = 400;
const BAD_GATEWAY: u16 = 502;
const ANY_TYPE: &str = "application/octet-stream";
const FAILED_TITLE: &str = "File not uploaded";

static META: PluginMeta = PluginMeta {
    id: "file-upload",
    name: "File Upload",
    description: "Uploads the files you attach to your own Zipline, S3-compatible or WebDAV server, or to nest.rip, instead of Discord, and sends their links. The upload starts the moment a file is attached, and vibecord never deletes one: a file you attach and do not send stays on the host. When an upload fails the message is not sent; it never goes to Discord instead. Does nothing until the service you pick is filled in.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[],
    chat_commands: &[],
    settings: &[
        SettingSpec::choice(
            SERVICE,
            "Where files go.",
            ZIPLINE,
            &[
                (ZIPLINE, "Zipline"),
                (NEST, "Nest (nest.rip)"),
                (S3, "S3-compatible storage"),
                (WEBDAV, "WebDAV"),
            ],
        ),
        SettingSpec::text(
            ADDRESS,
            "Your server: https://, or http:// only on this machine. S3: the endpoint without the bucket. WebDAV: the folder files go into, which must exist.",
            "",
        )
        .accepting(TextRule::ServerAddress)
        .requires(WITH_ADDRESS),
        SettingSpec::text(TOKEN, "Your Zipline or Nest API token.", "")
            .requires(WITH_TOKEN)
            .secret(),
        SettingSpec::text(REGION, "The region the bucket is in.", "us-east-1").requires(WITH_S3),
        SettingSpec::text(BUCKET, "The bucket files go into.", "").requires(WITH_S3),
        SettingSpec::text(ACCESS_KEY, "The access key id.", "")
            .requires(WITH_S3)
            .secret(),
        SettingSpec::text(SECRET_KEY, "The secret access key.", "")
            .requires(WITH_S3)
            .secret(),
        SettingSpec::text(USERNAME, "Your user name; leave empty if it needs none.", "")
            .requires(WITH_WEBDAV),
        SettingSpec::text(PASSWORD, "Your password, an app password if you can.", "")
            .requires(WITH_WEBDAV)
            .secret(),
        SettingSpec::text(
            PUBLIC_URL,
            "The address others can open the bucket or folder at without signing in; the file's name is added to it.",
            "",
        )
        .accepting(TextRule::ServerAddress)
        .requires(WITH_PUBLIC_URL),
        SettingSpec::integer(
            ONLY_OVER_MB,
            "Only take files larger than this many MB and leave the rest to Discord; 0 takes every file.",
            0,
            0,
            100_000,
        ),
    ],
};

#[derive(Clone, Debug, PartialEq, Eq)]
enum Progress {
    Waiting,
    Uploading,
    Failed,
    Done { link: String },
}

#[derive(Clone, Debug)]
struct Slot {
    stored: String,
    service: Option<Service>,
    progress: Progress,
    told: bool,
}

struct Placed {
    position: usize,
    answer: Value,
}

pub struct FileUpload {
    service: Option<Service>,
    only_over: u64,
    slots: Bounded<String, Slot>,
    batches: Bounded<String, Vec<Placed>>,
    effects: Vec<Effect>,
}

impl Default for FileUpload {
    fn default() -> Self {
        Self {
            service: None,
            only_over: 0,
            slots: Bounded::new(KEPT_SLOTS),
            batches: Bounded::new(KEPT_BATCHES),
            effects: Vec::new(),
        }
    }
}

fn random_name() -> Option<String> {
    let mut random = [0; RANDOM_BYTES];

    graviola::random::fill(&mut random).ok()?;

    Some(encoding::hex(&random))
}

fn stored_name(original: &str) -> Option<String> {
    let random = random_name()?;

    Some(match file_names::extension(original) {
        Some(extension) => format!("{random}.{}", extension.to_ascii_lowercase()),
        None => random,
    })
}

fn content_type<'a>(stored: &str, sent: Option<&'a str>) -> &'a str {
    file_names::extension(stored)
        .and_then(file_names::media_type)
        .or(sent)
        .unwrap_or(ANY_TYPE)
}

fn refusal(status: u16, message: &str) -> SyntheticResponse {
    SyntheticResponse::json(status, json!({ "message": message, "code": 0 }))
}

fn slot_token(attachment: &Value) -> Option<&str> {
    attachment
        .get("uploaded_filename")?
        .as_str()?
        .strip_prefix(UPLOADED_PREFIX)?
        .split('/')
        .next()
}

fn is_spoiler(attachment: &Value) -> bool {
    attachment
        .get("filename")
        .and_then(Value::as_str)
        .is_some_and(|name| name.starts_with(file_names::SPOILER_PREFIX))
        || attachment.get("is_spoiler").and_then(Value::as_bool) == Some(true)
}

fn clear_voice_flag(body: &mut Map<String, Value>) {
    if let Some(flags) = body.get("flags").and_then(Value::as_u64) {
        body.insert("flags".to_owned(), json!(flags & !VOICE_MESSAGE_FLAG));
    }
}

impl FileUpload {
    fn takes(&self, file: &Value) -> bool {
        self.only_over == 0
            || file
                .get("file_size")
                .and_then(Value::as_u64)
                .is_some_and(|size| size > self.only_over)
    }

    fn place(&mut self, host: &str, position: usize, file: &Value) -> Option<Placed> {
        let filename = file.get("filename").and_then(Value::as_str)?;
        let stored = stored_name(filename)?;
        let token = random_name()?;

        let mut answer = json!({
            "upload_url": format!("https://{host}{UPLOAD_PATH}{token}"),
            "upload_filename": format!("{UPLOADED_PREFIX}{token}/{filename}"),
        });

        if let Some(id) = file.get("id") {
            answer["id"] = id.clone();
        }

        self.slots.insert(
            token,
            Slot {
                stored,
                service: None,
                progress: Progress::Waiting,
                told: false,
            },
        );

        Some(Placed { position, answer })
    }

    fn answer_attach(&mut self, request: &mut RestRequest) -> RequestFlow {
        let unreadable = || {
            RequestFlow::Respond(refusal(
                BAD_REQUEST,
                "vibecord could not read this upload, so it was not sent anywhere",
            ))
        };

        let files = request
            .body
            .as_mut()
            .and_then(|body| body.get_mut("files"))
            .and_then(Value::as_array_mut);

        let Some(files) = files else {
            return if self.only_over == 0 {
                unreadable()
            } else {
                RequestFlow::Forward
            };
        };

        let mut placed = Vec::new();
        let mut left = Vec::new();

        for (position, file) in files.iter().enumerate() {
            if !self.takes(file) {
                left.push(file.clone());
                continue;
            }

            match self.place(&request.head.host, position, file) {
                Some(slot) => placed.push(slot),
                None => return unreadable(),
            }
        }

        if placed.is_empty() {
            return RequestFlow::Forward;
        }

        if left.is_empty() {
            let answers: Vec<_> = placed.into_iter().map(|slot| slot.answer).collect();

            return RequestFlow::Respond(SyntheticResponse::json(
                200,
                json!({ "attachments": answers }),
            ));
        }

        *files = left;

        let (Some(route), Some(tag)) = (request.head.api_route(), random_name()) else {
            return unreadable();
        };
        let body = request.body.clone().unwrap_or_default();

        self.batches.insert(tag.clone(), placed);

        RequestFlow::Fetch(vec![
            Fetch::discord(Method::POST, route).json(body).tagged(tag),
        ])
    }

    fn fail(&mut self, token: &str, reason: &str) -> SyntheticResponse {
        if let Some(slot) = self.slots.get_mut(&token.to_owned()) {
            if !matches!(slot.progress, Progress::Done { .. }) {
                slot.progress = Progress::Failed;
            }

            if !mem::replace(&mut slot.told, true) {
                self.effects
                    .push(Effect::Notify(Notice::new(FAILED_TITLE, reason)));
            }
        }

        refusal(BAD_GATEWAY, reason)
    }

    fn links(&self, attachments: &[Value]) -> Result<Vec<String>, &'static str> {
        attachments
            .iter()
            .filter_map(|attachment| Some((attachment, slot_token(attachment)?)))
            .map(|(attachment, token)| {
                let slot = self.slots.get(&token.to_owned()).ok_or(
                    "vibecord no longer knows one of the files; remove it and attach it again",
                )?;

                match &slot.progress {
                    Progress::Done { link } if is_spoiler(attachment) => Ok(format!("||{link}||")),
                    Progress::Done { link } => Ok(link.clone()),

                    Progress::Failed => {
                        Err("a file did not reach your host; remove it and attach it again")
                    }

                    Progress::Waiting | Progress::Uploading => {
                        Err("a file is still uploading to your host")
                    }
                }
            })
            .collect()
    }

    fn refuse_send(&mut self, reason: &str) -> RequestFlow {
        self.effects
            .push(Effect::Notify(Notice::new("Message not sent", reason)));

        RequestFlow::Respond(refusal(BAD_REQUEST, reason))
    }

    fn answer_send(&mut self, limit: usize, request: &mut RestRequest) -> RequestFlow {
        let Some(body) = request.body.as_mut().and_then(Value::as_object_mut) else {
            return RequestFlow::Forward;
        };
        let Some(attachments) = body.get("attachments").and_then(Value::as_array) else {
            return RequestFlow::Forward;
        };

        let links = match self.links(attachments) {
            Ok(links) if links.is_empty() => return RequestFlow::Forward,
            Ok(links) => links,
            Err(reason) => return self.refuse_send(reason),
        };
        let kept: Vec<_> = attachments
            .iter()
            .filter(|attachment| slot_token(attachment).is_none())
            .cloned()
            .collect();

        let text = body
            .get("content")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let content = Some(text)
            .filter(|text| !text.is_empty())
            .into_iter()
            .chain(links.iter().map(String::as_str))
            .collect::<Vec<_>>()
            .join("\n");

        if content.chars().count() > limit {
            return self.refuse_send(&format!(
                "with the links to your files the message is longer than {limit} characters"
            ));
        }

        body.insert("content".to_owned(), Value::String(content));

        if kept.is_empty() {
            body.remove("attachments");
            clear_voice_flag(body);
        } else {
            body.insert("attachments".to_owned(), Value::Array(kept));
        }

        RequestFlow::Forward
    }
}

fn token_of(head: &RequestHead) -> Option<&str> {
    head.path.strip_prefix(UPLOAD_PATH)
}

impl Plugin for FileUpload {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn configure(&mut self, settings: &PluginSettings) {
        let megabytes = u64::try_from(settings.integer(ONLY_OVER_MB)).unwrap_or(0);

        self.service = Service::read(settings);
        self.only_over = megabytes * BYTES_PER_MB;
    }

    fn take_effects(&mut self) -> Vec<Effect> {
        mem::take(&mut self.effects)
    }

    fn wants_request(&self, head: &RequestHead) -> bool {
        routes::is_message_send(head)
            || (self.service.is_some() && routes::is_attachment_upload(head))
    }

    fn on_request(&mut self, context: HookContext<'_>, request: &mut RestRequest) -> RequestFlow {
        if routes::is_message_send(&request.head) {
            self.answer_send(typed_send::length_limit(context.session), request)
        } else {
            self.answer_attach(request)
        }
    }

    fn on_request_fetched(
        &mut self,
        _context: HookContext<'_>,
        _request: &mut RestRequest,
        fetched: &[Fetched],
    ) -> RequestFlow {
        let failed = || {
            RequestFlow::Respond(refusal(
                BAD_GATEWAY,
                "Discord did not answer for the files left to it",
            ))
        };
        let Some(fetched) = fetched.first() else {
            return failed();
        };
        let tag = &fetched.fetch.tag;

        let placed = self.batches.get_mut(tag).map(mem::take).unwrap_or_default();

        self.batches.remove(tag);

        let Some(response) = fetched.response() else {
            return failed();
        };
        let Some(mut body) = response.json() else {
            return failed();
        };

        if !response.is_success() {
            return RequestFlow::Respond(SyntheticResponse::json(response.status, body));
        }

        let Some(attachments) = body.get_mut("attachments").and_then(Value::as_array_mut) else {
            return failed();
        };

        for slot in placed {
            attachments.insert(slot.position.min(attachments.len()), slot.answer);
        }

        RequestFlow::Respond(SyntheticResponse::json(response.status, body))
    }

    fn wants_upload(&self, head: &RequestHead) -> bool {
        head.method == Method::PUT
            && token_of(head).is_some_and(|token| self.slots.contains(&token.to_owned()))
    }

    fn on_upload(&mut self, context: HookContext<'_>, request: &UploadRequest) -> UploadFlow {
        let Some(token) = token_of(&request.head) else {
            return UploadFlow::Ignore;
        };
        let Some(slot) = self.slots.get_mut(&token.to_owned()) else {
            return UploadFlow::Ignore;
        };

        let upload = self.service.as_ref().and_then(|service| {
            let content_type = content_type(&slot.stored, request.content_type.as_deref());

            service.upload(&slot.stored, content_type, context.now)
        });

        match upload {
            Some(upload) => {
                slot.service = self.service.clone();

                if !matches!(slot.progress, Progress::Done { .. }) {
                    slot.progress = Progress::Uploading;
                }

                UploadFlow::Stream(upload)
            }

            None => UploadFlow::Respond(
                self.fail(token, "File Upload's settings are no longer complete"),
            ),
        }
    }

    fn on_uploaded(
        &mut self,
        _context: HookContext<'_>,
        request: &UploadRequest,
        uploaded: &Uploaded,
    ) -> SyntheticResponse {
        let token = token_of(&request.head).unwrap_or_default();

        let answer = match uploaded {
            Ok(answer) => answer,

            Err(UploadError::ClientGone) => {
                if let Some(slot) = self.slots.get_mut(&token.to_owned())
                    && slot.progress == Progress::Uploading
                {
                    slot.progress = Progress::Failed;
                }

                return refusal(BAD_GATEWAY, &UploadError::ClientGone.to_string());
            }

            Err(error) => return self.fail(token, &error.to_string()),
        };

        let Some((stored, service)) = self
            .slots
            .get(&token.to_owned())
            .and_then(|slot| Some((slot.stored.clone(), slot.service.clone()?)))
        else {
            return refusal(BAD_GATEWAY, "vibecord no longer knows this file");
        };
        let host = service.host();

        if !answer.is_success() {
            let reason = format!("{host} refused the file with HTTP {}", answer.status);

            return self.fail(token, &reason);
        }

        let Some(link) = service.link(&stored, answer) else {
            let reason = format!("{host} took the file but gave no link to it");

            return self.fail(token, &reason);
        };

        if let Some(slot) = self.slots.get_mut(&token.to_owned()) {
            slot.progress = Progress::Done { link };
        }

        SyntheticResponse {
            status: 200,
            body: None,
            raw: None,
        }
    }
}
