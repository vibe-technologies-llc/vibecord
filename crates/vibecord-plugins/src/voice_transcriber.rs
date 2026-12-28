use std::{collections::HashMap, time::Duration};

use http::Method;
use serde_json::Value;
use vibecord_plugin_api::{
    CommandReply, Fetch, Fetched, HookContext, Invocation, MessageCommand, MessageInvocation,
    Plugin, PluginMeta, PluginSettings, SettingSpec, Snowflake, TextRule, Timestamp,
    is_loopback_http,
};
use vibecord_surface::{MediaHosts, Surface};

use crate::{bounded::Bounded, markdown, multipart::Form, refusal, target};

const TRANSCRIBE: &str = "Transcribe";
const ENDPOINT: &str = "endpoint";
const MODEL: &str = "model";
const LANGUAGE: &str = "language";
const API_KEY: &str = "api_key";
const AUDIO_TAG: &str = "audio";
const ANSWER_TAG: &str = "answer:";
const VOICE_MESSAGE_FLAG: u64 = 1 << 13;
const MAX_AUDIO_BYTES: u64 = 25 * 1024 * 1024;
const PART_BYTES: u64 = 8 * 1024 * 1024;
const PARTIAL_CONTENT: u16 = 206;
const DOWNLOAD_LIMIT: Duration = Duration::from_secs(60);
const TRANSCRIPTION_LIMIT: Duration = Duration::from_secs(300);
const PENDING_MILLIS: i64 = 6 * 60_000;
const KEPT_TRANSCRIPTS: usize = 200;
const MAX_SHOWN_CHARS: usize = 3800;
const MAX_PROBLEM_CHARS: usize = 300;
const HTTPS: &str = "https://";
const NOT_VOICE: &str = "This is not a voice message or an audio attachment.";
const TOO_LARGE: &str = "Audio over 25 MB is not transcribed.";
const NO_DOWNLOAD: &str = "The audio could not be downloaded.";

static META: PluginMeta = PluginMeta {
    id: "voice-message-transcriber",
    name: "Voice Message Transcriber",
    description: "Adds Transcribe to the Apps menu: sends a voice message's audio off this machine to the transcription endpoint you set, unless that runs here, and shows the text to you only.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[MessageCommand {
        name: TRANSCRIBE,
        description: "Sends the audio to your transcription endpoint.",
        icon: None,
    }],
    chat_commands: &[],
    settings: &[
        SettingSpec::text(
            ENDPOINT,
            "The OpenAI-compatible /audio/transcriptions address: https, or http on this machine.",
            "",
        )
        .accepting(TextRule::ServerAddress),
        SettingSpec::text(MODEL, "The model name the endpoint expects, if any.", ""),
        SettingSpec::text(
            LANGUAGE,
            "The spoken language as an ISO 639-1 code (en, fr); empty lets the endpoint detect it.",
            "",
        ),
        SettingSpec::text(
            API_KEY,
            "Your key for the endpoint; leave empty if it needs none.",
            "",
        )
        .secret(),
    ],
};

struct Audio<'a> {
    name: &'a str,
    kind: &'a str,
    url: &'a str,
    size: u64,
}

pub struct VoiceMessageTranscriber {
    media: MediaHosts,
    endpoint: String,
    model: String,
    language: String,
    api_key: String,
    generation: u64,
    pending: HashMap<Snowflake, Timestamp>,
    transcripts: Bounded<Snowflake, String>,
}

fn request_to(endpoint: &str) -> Option<Fetch> {
    if let Some(rest) = endpoint.strip_prefix(HTTPS) {
        return (!rest.is_empty()).then(|| Fetch::server(Method::POST, endpoint));
    }

    is_loopback_http(endpoint).then(|| Fetch::loopback(Method::POST, endpoint))
}

fn audio_kind(attachment: &Value) -> Option<&str> {
    attachment
        .get("content_type")
        .and_then(Value::as_str)
        .filter(|kind| kind.starts_with("audio/") && kind.bytes().all(|byte| byte >= b' '))
}

fn parts_of(url: &str, size: u64) -> Vec<Fetch> {
    let whole = || {
        Fetch::web(Method::GET, url)
            .without_redirects()
            .within(DOWNLOAD_LIMIT)
    };

    if size <= PART_BYTES {
        return vec![whole().tagged(AUDIO_TAG)];
    }

    (0..size.div_ceil(PART_BYTES))
        .map(|part| {
            let start = part * PART_BYTES;
            let end = (start + PART_BYTES).min(size) - 1;

            whole()
                .header("Range", format!("bytes={start}-{end}"))
                .tagged(AUDIO_TAG)
        })
        .collect()
}

fn downloaded(fetched: &[Fetched]) -> Option<Vec<u8>> {
    let ranged = fetched.len() > 1;
    let mut audio = Vec::new();

    for part in fetched {
        let response = part
            .success()
            .filter(|response| !ranged || response.status == PARTIAL_CONTENT)?;

        audio.extend_from_slice(&response.body);
    }

    (!audio.is_empty() && audio.len() as u64 <= MAX_AUDIO_BYTES).then_some(audio)
}

fn problem_of(answer: &Fetched) -> Option<String> {
    let problem = refusal::of(answer)?;
    let detail = answer
        .response()
        .and_then(|response| response.json())
        .and_then(|body| {
            body.pointer("/error/message")
                .and_then(Value::as_str)
                .map(str::to_owned)
        });

    Some(markdown::literal(
        &detail.unwrap_or(problem),
        MAX_PROBLEM_CHARS,
    ))
}

impl VoiceMessageTranscriber {
    pub fn new(surface: &Surface) -> Self {
        Self {
            media: surface.media.clone(),
            endpoint: String::new(),
            model: String::new(),
            language: String::new(),
            api_key: String::new(),
            generation: 0,
            pending: HashMap::new(),
            transcripts: Bounded::new(KEPT_TRANSCRIPTS),
        }
    }

    fn audio<'a>(&self, message: &'a Value) -> Option<Audio<'a>> {
        let prefix = format!("https://{}/", self.media.cdn);
        let voice = message
            .get("flags")
            .and_then(Value::as_u64)
            .is_some_and(|flags| flags & VOICE_MESSAGE_FLAG != 0);

        let attachment = message
            .get("attachments")?
            .as_array()?
            .iter()
            .find(|attachment| voice || audio_kind(attachment).is_some())?;

        Some(Audio {
            name: attachment
                .get("filename")
                .and_then(Value::as_str)
                .unwrap_or("voice-message.ogg"),
            kind: audio_kind(attachment).unwrap_or("audio/ogg"),
            url: attachment
                .get("url")?
                .as_str()
                .filter(|url| url.starts_with(&prefix))?,
            size: attachment.get("size")?.as_u64()?,
        })
    }

    fn upload(&self, audio: &Audio<'_>, data: &[u8]) -> Option<Fetch> {
        let mut form = Form::new()
            .file("file", audio.name, audio.kind, data)
            .text("response_format", "json");

        for (name, value) in [("model", &self.model), ("language", &self.language)] {
            if !value.is_empty() {
                form = form.text(name, value);
            }
        }

        let (content_type, body) = form.finish();

        let mut request = request_to(&self.endpoint)?
            .bytes(content_type, body)
            .within(TRANSCRIPTION_LIMIT)
            .tagged(format!("{ANSWER_TAG}{}", self.generation));

        if !self.api_key.is_empty() {
            request = request.header("Authorization", format!("Bearer {}", self.api_key));
        }

        Some(request)
    }

    fn answered(&mut self, message: Snowflake, answer: &Fetched) -> CommandReply {
        self.pending.remove(&message);

        if let Some(problem) = problem_of(answer) {
            return CommandReply::text(format!("The endpoint did not answer: {problem}"));
        }

        let text = answer
            .success_json()
            .and_then(|body| Some(body.get("text")?.as_str()?.trim().to_owned()));

        let Some(text) = text else {
            return CommandReply::text("The endpoint's answer had no text.");
        };

        let shown = if text.is_empty() {
            "No speech was heard in this audio.".to_owned()
        } else {
            markdown::literal(&text, MAX_SHOWN_CHARS)
        };

        let current =
            answer.fetch.tag.strip_prefix(ANSWER_TAG) == Some(&self.generation.to_string());

        if current {
            self.transcripts.insert(message, shown.clone());
        }

        CommandReply::text(shown)
    }

    fn give_up(&mut self, message: Snowflake, why: &str) -> CommandReply {
        self.pending.remove(&message);

        CommandReply::text(why)
    }
}

impl Plugin for VoiceMessageTranscriber {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn configure(&mut self, settings: &PluginSettings) {
        let text = |key| settings.text(key).trim().to_owned();
        let (endpoint, model, language) = (text(ENDPOINT), text(MODEL), text(LANGUAGE));

        if (&endpoint, &model, &language) != (&self.endpoint, &self.model, &self.language) {
            self.generation += 1;
            self.transcripts.clear();
            self.pending.clear();
        }

        self.endpoint = endpoint;
        self.model = model;
        self.language = language;
        self.api_key = text(API_KEY);
    }

    fn on_message_command(
        &mut self,
        context: HookContext<'_>,
        invocation: &MessageInvocation<'_>,
    ) -> CommandReply {
        if let Some(transcript) = self.transcripts.get(&invocation.message_id) {
            return CommandReply::text(transcript.clone());
        }

        if request_to(&self.endpoint).is_none() {
            return CommandReply::text(
                "Set Voice Message Transcriber's `endpoint` to an https address, or http on localhost.",
            );
        }

        let Some(message) = invocation.message else {
            return CommandReply::text(target::UNAVAILABLE);
        };
        let Some(audio) = self.audio(message) else {
            return CommandReply::text(NOT_VOICE);
        };

        if audio.size > MAX_AUDIO_BYTES {
            return CommandReply::text(TOO_LARGE);
        }

        let now = context.now.unix_millis;

        self.pending
            .retain(|_, since| now - since.unix_millis < PENDING_MILLIS);

        if self.pending.contains_key(&invocation.message_id) {
            return CommandReply::text("This one is still being transcribed.");
        }

        let parts = parts_of(audio.url, audio.size);

        self.pending.insert(invocation.message_id, context.now);

        CommandReply::fetching(parts)
    }

    fn on_fetched(
        &mut self,
        _context: HookContext<'_>,
        invocation: Invocation<'_>,
        fetched: &[Fetched],
    ) -> CommandReply {
        let Invocation::Message(invocation) = invocation else {
            return CommandReply::default();
        };
        let id = invocation.message_id;

        if let Some(answer) = fetched
            .iter()
            .find(|item| item.fetch.tag.starts_with(ANSWER_TAG))
        {
            return self.answered(id, answer);
        }

        let Some(audio) = invocation.message.and_then(|message| self.audio(message)) else {
            return self.give_up(id, target::UNAVAILABLE);
        };
        let Some(data) = downloaded(fetched) else {
            return self.give_up(id, NO_DOWNLOAD);
        };

        match self.upload(&audio, &data) {
            Some(request) => CommandReply::fetching(vec![request]),
            None => self.give_up(id, "The endpoint is no longer set."),
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use vibecord_plugin_api::{FetchError, FetchResponse, FetchTarget, Session};

    use super::*;
    use crate::testing::{configured, context, reconfigure};

    const URL: &str = "https://cdn.discordapp.com/attachments/1/2/voice-message.ogg?ex=1";

    fn plugin() -> VoiceMessageTranscriber {
        configured(
            VoiceMessageTranscriber::new(&Surface::default()),
            json!({
                "endpoint": "http://localhost:8000/v1/audio/transcriptions",
                "model": "whisper-1",
                "language": "en",
                "api_key": "k",
            }),
        )
    }

    fn voice(size: u64) -> Value {
        json!({ "flags": 8192, "attachments": [{
            "filename": "voice-message.ogg",
            "content_type": "audio/ogg",
            "url": URL,
            "size": size,
        }] })
    }

    fn invocation(message: &Value) -> MessageInvocation<'_> {
        MessageInvocation {
            command: TRANSCRIBE,
            message_id: Snowflake(30),
            channel_id: Snowflake(5),
            guild_id: None,
            message: Some(message),
        }
    }

    fn command(plugin: &mut VoiceMessageTranscriber, message: &Value) -> CommandReply {
        let session = Session::default();

        plugin.on_message_command(context(&session), &invocation(message))
    }

    fn fetched(
        plugin: &mut VoiceMessageTranscriber,
        message: &Value,
        results: Vec<Fetched>,
    ) -> CommandReply {
        let session = Session::default();

        plugin.on_fetched(
            context(&session),
            Invocation::Message(invocation(message)),
            &results,
        )
    }

    fn answered(fetch: Fetch, status: u16, body: &[u8]) -> Fetched {
        Fetched {
            fetch,
            result: Ok(FetchResponse {
                status,
                content_type: None,
                body: body.to_vec(),
            }),
        }
    }

    fn upload(plugin: &mut VoiceMessageTranscriber, message: &Value) -> Fetch {
        let download = command(plugin, message).fetches.remove(0);

        fetched(plugin, message, vec![answered(download, 200, b"OggS")])
            .fetches
            .remove(0)
    }

    #[test]
    fn a_voice_message_is_downloaded_sent_and_answered_with_its_text_once() {
        let mut plugin = plugin();
        let message = voice(4);

        let download = command(&mut plugin, &message).fetches.remove(0);

        assert!(matches!(&download.target, FetchTarget::Web { url } if url == URL));
        assert!(download.headers.is_empty() && !download.follow_redirects);

        let busy = command(&mut plugin, &message);
        let request = fetched(
            &mut plugin,
            &message,
            vec![answered(download, 200, b"OggS")],
        )
        .fetches
        .remove(0);
        let sent = request.raw.clone().unwrap();
        let body = String::from_utf8(sent.data).unwrap();

        assert!(busy.fetches.is_empty());
        assert!(matches!(request.target, FetchTarget::Loopback { .. }));
        assert_eq!(request.timeout, Some(TRANSCRIPTION_LIMIT));
        assert_eq!(
            request.headers,
            vec![("Authorization".to_owned(), "Bearer k".to_owned())]
        );
        assert!(sent.content_type.starts_with("multipart/form-data"));
        assert!(body.contains("filename=\"voice-message.ogg\""));
        assert!(body.contains("Content-Type: audio/ogg\r\n\r\nOggS\r\n"));
        assert!(body.contains("name=\"model\"\r\n\r\nwhisper-1"));
        assert!(body.contains("name=\"language\"\r\n\r\nen"));

        let reply = fetched(
            &mut plugin,
            &message,
            vec![answered(request, 200, br#"{"text":" hi @everyone "}"#)],
        );
        let again = command(&mut plugin, &message);

        assert_eq!(reply.content, "hi @\u{200b}everyone");
        assert!(reply.dispatches.is_empty());
        assert_eq!(again, CommandReply::text("hi @\u{200b}everyone"));
    }

    #[test]
    fn large_audio_is_downloaded_in_parts_and_over_the_limit_not_at_all() {
        let mut plugin = plugin();

        let parts = command(&mut plugin, &voice(PART_BYTES + 2)).fetches;
        let ranges: Vec<&str> = parts
            .iter()
            .map(|part| part.headers[0].1.as_str())
            .collect();
        let ignored_range: Vec<Fetched> = parts
            .iter()
            .map(|part| answered(part.clone(), 200, b"x"))
            .collect();

        assert_eq!(ranges, ["bytes=0-8388607", "bytes=8388608-8388609"]);
        assert_eq!(
            downloaded(&[
                answered(parts[0].clone(), 206, b"ab"),
                answered(parts[1].clone(), 206, b"c"),
            ]),
            Some(b"abc".to_vec())
        );
        assert_eq!(downloaded(&ignored_range), None);
        assert_eq!(
            command(&mut plugin, &voice(MAX_AUDIO_BYTES + 1)).content,
            TOO_LARGE
        );
    }

    #[test]
    fn only_audio_on_discords_cdn_is_read() {
        let mut plugin = plugin();
        let picture = json!({ "attachments": [{
            "content_type": "image/png", "url": URL, "size": 4,
        }] });
        let elsewhere = json!({ "flags": 8192, "attachments": [{
            "url": "https://example.com/a.ogg", "size": 4,
        }] });
        let song = json!({ "attachments": [{
            "content_type": "audio/mpeg", "url": URL, "size": 4,
        }] });

        for refused in [picture, elsewhere, json!({}), json!({ "attachments": 3 })] {
            assert_eq!(command(&mut plugin, &refused).content, NOT_VOICE);
        }

        assert!(command(&mut plugin, &song).is_deferred());
    }

    #[test]
    fn refusals_timeouts_and_failed_downloads_are_said_and_can_be_retried() {
        let mut plugin = plugin();
        let message = voice(4);

        let download = command(&mut plugin, &message).fetches.remove(0);
        let failed = fetched(&mut plugin, &message, vec![answered(download, 404, b"")]);

        assert_eq!(failed.content, NO_DOWNLOAD);

        let request = upload(&mut plugin, &message);
        let refused = fetched(
            &mut plugin,
            &message,
            vec![answered(
                request,
                401,
                br#"{"error":{"message":"bad key"}}"#,
            )],
        );

        assert_eq!(refused.content, "The endpoint did not answer: bad key");

        let request = upload(&mut plugin, &message);
        let late = fetched(
            &mut plugin,
            &message,
            vec![Fetched {
                fetch: request,
                result: Err(FetchError::TimedOut {
                    host: "localhost".to_owned(),
                }),
            }],
        );

        assert_eq!(
            late.content,
            "The endpoint did not answer: localhost did not answer in time"
        );

        let request = upload(&mut plugin, &message);
        let odd = fetched(&mut plugin, &message, vec![answered(request, 200, b"nope")]);

        assert_eq!(odd.content, "The endpoint's answer had no text.");
        assert!(command(&mut plugin, &message).is_deferred());
    }

    #[test]
    fn changed_settings_forget_transcripts_and_an_unset_endpoint_is_said() {
        let mut plugin = plugin();
        let message = voice(4);

        let request = upload(&mut plugin, &message);

        fetched(
            &mut plugin,
            &message,
            vec![answered(request, 200, br#"{"text":"hello"}"#)],
        );
        reconfigure(
            &mut plugin,
            json!({ "endpoint": "https://stt.example:8443/v1/audio/transcriptions" }),
        );

        let request = upload(&mut plugin, &message);
        let body = String::from_utf8(request.raw.clone().unwrap().data).unwrap();

        assert!(matches!(request.target, FetchTarget::Server { .. }));
        assert!(request.headers.is_empty());
        assert!(!body.contains("name=\"model\"") && !body.contains("name=\"language\""));

        reconfigure(&mut plugin, json!({}));

        assert!(command(&mut plugin, &message).content.contains("endpoint"));
    }
}
