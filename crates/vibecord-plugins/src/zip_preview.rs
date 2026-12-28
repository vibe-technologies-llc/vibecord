use http::Method;
use serde_json::Value;
use vibecord_plugin_api::{
    CommandReply, Fetch, Fetched, HookContext, Invocation, MessageCommand, MessageInvocation,
    Plugin, PluginMeta,
};
use vibecord_surface::{MediaHosts, Surface};

use crate::target;

const ZIP_PREVIEW: &str = "Zip Preview";
const TAIL_TAG: &str = "tail";
const DIRECTORY_TAG: &str = "directory:";
const MAX_ARCHIVE_BYTES: u64 = 25 * 1024 * 1024;
const MAX_DIRECTORY_BYTES: u64 = 1024 * 1024;
const END_RECORD: usize = 22;
const MAX_COMMENT: usize = u16::MAX as usize;
const END_SIGNATURE: &[u8] = b"PK\x05\x06";
const ENTRY_SIGNATURE: &[u8] = b"PK\x01\x02";
const ENTRY_HEADER: usize = 46;
const UNKNOWN_32: u32 = u32::MAX;
const UNKNOWN_16: u16 = u16::MAX;
const MAX_SHOWN: usize = 50;
const MAX_NAME_CHARS: usize = 60;
const MAX_REPLY_CHARS: usize = 3800;
const ZIP_TYPES: &[&str] = &["application/zip", "application/x-zip-compressed"];
const UNREADABLE: &str = "The file could not be read as a ZIP archive.";
const ZIP64: &str = "This archive uses ZIP64, which is not read.";

static META: PluginMeta = PluginMeta {
    id: "zip-preview",
    name: "Zip Preview",
    description: "Adds Zip Preview to the Apps menu: the files listed in a ZIP attachment's index, without unpacking anything.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[MessageCommand {
        name: ZIP_PREVIEW,
        description: "Lists the files in the attached ZIP.",
        icon: None,
    }],
    chat_commands: &[],
    settings: &[],
};

pub struct ZipPreview {
    media: MediaHosts,
}

struct Archive<'a> {
    name: &'a str,
    url: &'a str,
    size: u64,
}

struct Directory {
    start: u64,
    length: u64,
    entries: u16,
}

fn is_zip(attachment: &Value) -> bool {
    let typed = attachment
        .get("content_type")
        .and_then(Value::as_str)
        .and_then(|kind| kind.split(';').next())
        .is_some_and(|kind| ZIP_TYPES.contains(&kind.trim()));
    let named = attachment
        .get("filename")
        .and_then(Value::as_str)
        .is_some_and(|name| name.to_ascii_lowercase().ends_with(".zip"));

    typed || named
}

fn u16_at(bytes: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(bytes.get(at..at + 2)?.try_into().ok()?))
}

fn u32_at(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
}

fn end_record(tail: &[u8]) -> Option<usize> {
    let last = tail.len().checked_sub(END_RECORD)?;

    (0..=last).rev().find(|&at| {
        tail[at..].starts_with(END_SIGNATURE)
            && u16_at(tail, at + 20)
                .is_some_and(|comment| at + END_RECORD + usize::from(comment) == tail.len())
    })
}

fn locate(tail: &[u8], size: u64) -> Result<Directory, &'static str> {
    let at = end_record(tail).ok_or(UNREADABLE)?;
    let entries = u16_at(tail, at + 10).ok_or(UNREADABLE)?;
    let length = u32_at(tail, at + 12).ok_or(UNREADABLE)?;

    if entries == UNKNOWN_16 || length == UNKNOWN_32 {
        return Err(ZIP64);
    }

    let from_end = u64::try_from(tail.len() - at).map_err(|_| UNREADABLE)?;
    let start = size
        .checked_sub(from_end)
        .and_then(|end| end.checked_sub(u64::from(length)))
        .ok_or(UNREADABLE)?;

    Ok(Directory {
        start,
        length: u64::from(length),
        entries,
    })
}

fn clean(name: &[u8]) -> String {
    let text: String = String::from_utf8_lossy(name)
        .chars()
        .filter(|&character| {
            !character.is_control()
                && !matches!(character, '`' | '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
        .collect();

    match text.char_indices().nth(MAX_NAME_CHARS) {
        Some((cut, _)) => format!("{}…", &text[..cut]),
        None => text,
    }
}

fn readable_size(bytes: u32) -> String {
    let size = f64::from(bytes);

    match bytes {
        UNKNOWN_32 => "over 4 GB".to_owned(),
        0..1024 => format!("{bytes} B"),
        1024..1_048_576 => format!("{:.1} KB", size / 1024.0),
        _ => format!("{:.1} MB", size / 1_048_576.0),
    }
}

fn entries(directory: &[u8]) -> Vec<(String, u32)> {
    let mut found = Vec::new();
    let mut rest = directory;

    while found.len() < MAX_SHOWN && rest.starts_with(ENTRY_SIGNATURE) {
        let (Some(size), Some(name), Some(extra), Some(comment)) = (
            u32_at(rest, 24),
            u16_at(rest, 28),
            u16_at(rest, 30),
            u16_at(rest, 32),
        ) else {
            break;
        };
        let name_end = ENTRY_HEADER + usize::from(name);

        let next = name_end + usize::from(extra) + usize::from(comment);
        let Some(bytes) = rest.get(ENTRY_HEADER..name_end) else {
            break;
        };

        found.push((clean(bytes), size));
        rest = rest.get(next..).unwrap_or_default();
    }

    found
}

fn listing(name: &str, total: u16, directory: &[u8]) -> String {
    let found = entries(directory);

    if found.is_empty() {
        return if total == 0 {
            "The archive is empty.".to_owned()
        } else {
            UNREADABLE.to_owned()
        };
    }

    let mut body = String::new();
    let mut shown = 0;

    for (entry, size) in &found {
        let line = format!("{entry}  ({})\n", readable_size(*size));

        if body.len() + line.len() > MAX_REPLY_CHARS {
            break;
        }

        body.push_str(&line);
        shown += 1;
    }

    let mut answer = format!(
        "**{}**: {total} entries\n```\n{body}```",
        clean(name.as_bytes()).replace(['*', '_'], "")
    );

    if usize::from(total) > shown {
        answer.push_str(&format!("\n-# {} more", usize::from(total) - shown));
    }

    answer
}

fn range(url: &str, bytes: String, tag: String) -> Fetch {
    Fetch::web(Method::GET, url)
        .header("Range", format!("bytes={bytes}"))
        .without_redirects()
        .tagged(tag)
}

impl ZipPreview {
    pub fn new(surface: &Surface) -> Self {
        Self {
            media: surface.media.clone(),
        }
    }

    fn archive<'a>(&self, message: &'a Value) -> Option<Archive<'a>> {
        let prefix = format!("https://{}/", self.media.cdn);
        let attachment = message
            .get("attachments")?
            .as_array()?
            .iter()
            .find(|attachment| is_zip(attachment))?;

        Some(Archive {
            name: attachment.get("filename")?.as_str()?,
            url: attachment
                .get("url")?
                .as_str()
                .filter(|url| url.starts_with(&prefix))?,
            size: attachment.get("size")?.as_u64()?,
        })
    }

    fn read_tail(archive: &Archive<'_>, body: &[u8]) -> CommandReply {
        let directory = match locate(body, archive.size) {
            Ok(directory) => directory,
            Err(problem) => return CommandReply::text(problem),
        };

        if directory.length > MAX_DIRECTORY_BYTES {
            return CommandReply::text("The archive's index is too large to read.");
        }

        let tail_start = archive.size.saturating_sub(body.len() as u64);

        if let Some(offset) = directory.start.checked_sub(tail_start) {
            let held = usize::try_from(offset)
                .ok()
                .and_then(|offset| body.get(offset..))
                .unwrap_or_default();

            return CommandReply::text(listing(archive.name, directory.entries, held));
        }

        let end = directory.start + directory.length - 1;

        CommandReply::fetching(vec![range(
            archive.url,
            format!("{}-{end}", directory.start),
            format!("{DIRECTORY_TAG}{}", directory.entries),
        )])
    }
}

impl Plugin for ZipPreview {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn on_message_command(
        &mut self,
        _context: HookContext<'_>,
        invocation: &MessageInvocation<'_>,
    ) -> CommandReply {
        let Some(message) = invocation.message else {
            return CommandReply::text(target::UNAVAILABLE);
        };
        let Some(archive) = self.archive(message) else {
            return CommandReply::text("This message has no ZIP attachment.");
        };

        if archive.size > MAX_ARCHIVE_BYTES {
            return CommandReply::text("ZIP files over 25 MB are not read.");
        }

        let tail = (END_RECORD + MAX_COMMENT) as u64;

        CommandReply::fetching(vec![range(
            archive.url,
            format!("-{}", tail.min(archive.size.max(1))),
            TAIL_TAG.to_owned(),
        )])
    }

    fn on_fetched(
        &mut self,
        _context: HookContext<'_>,
        invocation: Invocation<'_>,
        fetched: &[Fetched],
    ) -> CommandReply {
        let message = match invocation {
            Invocation::Message(invocation) => invocation.message,
            Invocation::Chat(_) => None,
        };
        let Some(archive) = message.and_then(|message| self.archive(message)) else {
            return CommandReply::text(target::UNAVAILABLE);
        };
        let Some(item) = fetched.first() else {
            return CommandReply::text(UNREADABLE);
        };
        let Some(response) = item.success() else {
            return CommandReply::text("The file could not be downloaded.");
        };

        match item.fetch.tag.strip_prefix(DIRECTORY_TAG) {
            Some(total) => CommandReply::text(listing(
                archive.name,
                total.parse().unwrap_or_default(),
                &response.body,
            )),

            None => Self::read_tail(&archive, &response.body),
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use vibecord_plugin_api::{FetchResponse, Session, Snowflake};

    use super::*;
    use crate::testing::context;

    fn zip(names: &[&str], comment: &[u8]) -> Vec<u8> {
        let mut data = vec![0; 100];
        let mut directory = Vec::new();

        for name in names {
            let mut header = vec![0; ENTRY_HEADER];

            header[..4].copy_from_slice(ENTRY_SIGNATURE);
            header[24..28].copy_from_slice(&2048_u32.to_le_bytes());
            header[28..30].copy_from_slice(&(name.len() as u16).to_le_bytes());
            directory.extend(header);
            directory.extend(name.as_bytes());
        }

        let mut end = vec![0; END_RECORD];

        end[..4].copy_from_slice(END_SIGNATURE);
        end[10..12].copy_from_slice(&(names.len() as u16).to_le_bytes());
        end[12..16].copy_from_slice(&(directory.len() as u32).to_le_bytes());
        end[16..20].copy_from_slice(&100_u32.to_le_bytes());
        end[20..22].copy_from_slice(&(comment.len() as u16).to_le_bytes());

        data.extend(directory);
        data.extend(end);
        data.extend(comment);
        data
    }

    fn message(size: usize) -> Value {
        json!({ "attachments": [{
            "filename": "a.zip",
            "url": "https://cdn.discordapp.com/attachments/1/2/a.zip?ex=1",
            "size": size,
        }] })
    }

    fn invocation(message: &Value) -> MessageInvocation<'_> {
        MessageInvocation {
            command: ZIP_PREVIEW,
            message_id: Snowflake(1),
            channel_id: Snowflake(2),
            guild_id: None,
            message: Some(message),
        }
    }

    fn reply(message: &Value, fetch: Fetch, body: Vec<u8>) -> CommandReply {
        let session = Session::default();

        ZipPreview::new(&Surface::default()).on_fetched(
            context(&session),
            Invocation::Message(invocation(message)),
            &[Fetched {
                fetch,
                result: Ok(FetchResponse {
                    status: 206,
                    content_type: None,
                    body,
                }),
            }],
        )
    }

    fn command(message: &Value) -> CommandReply {
        let session = Session::default();

        ZipPreview::new(&Surface::default())
            .on_message_command(context(&session), &invocation(message))
    }

    #[test]
    fn the_index_at_the_end_is_listed_with_clean_names() {
        let data = zip(&["docs/readme.md", "a`b\u{202e}\nc"], b"hello");
        let message = message(data.len());

        let asked = command(&message).fetches.remove(0);

        assert_eq!(
            asked.headers,
            vec![("Range".to_owned(), format!("bytes=-{}", data.len()))]
        );
        assert_eq!(
            reply(&message, asked, data).content,
            "**a.zip**: 2 entries\n```\ndocs/readme.md  (2.0 KB)\nabc  (2.0 KB)\n```"
        );
    }

    #[test]
    fn an_index_before_the_tail_is_asked_for_by_range() {
        let data = zip(&["one", "two"], b"");
        let message = message(data.len());
        let tail = data[data.len() - 40..].to_vec();
        let asked = command(&message).fetches.remove(0);

        let second = reply(&message, asked, tail).fetches.remove(0);
        let directory = data[100..data.len() - END_RECORD].to_vec();

        assert_eq!(
            second.headers,
            vec![(
                "Range".to_owned(),
                format!("bytes=100-{}", data.len() - END_RECORD - 1)
            )]
        );
        assert!(
            reply(&message, second, directory)
                .content
                .contains("two  (2.0 KB)")
        );
    }

    #[test]
    fn large_foreign_and_broken_files_are_refused() {
        let elsewhere = json!({ "attachments": [{ "filename": "a.zip", "url": "https://example.com/a.zip", "size": 9 }] });
        let asked = command(&message(9)).fetches.remove(0);

        assert!(
            command(&message(30 * 1024 * 1024))
                .content
                .contains("25 MB")
        );
        assert!(command(&elsewhere).fetches.is_empty());
        assert_eq!(
            reply(&message(9), asked, b"PK\x05\x06ooops".to_vec()).content,
            UNREADABLE
        );
        assert!(entries(b"PK\x01\x02short").is_empty());
    }

    #[test]
    fn many_entries_are_capped_and_counted() {
        let names: Vec<String> = (0..60).map(|index| format!("f{index}")).collect();
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        let data = zip(&names, b"");
        let message = message(data.len());
        let asked = command(&message).fetches.remove(0);

        let answer = reply(&message, asked, data).content;

        assert_eq!(answer.matches("2.0 KB").count(), MAX_SHOWN);
        assert!(answer.ends_with("-# 10 more"));
    }
}
