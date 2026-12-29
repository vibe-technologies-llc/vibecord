use http::Method;
use serde_json::{Value, json};
use vibecord_plugin_api::{
    ChatCommand, ChatInvocation, CommandReply, Fetch, Fetched, HookContext, Invocation,
    MessageCommand, MessageInvocation, Plugin, PluginMeta, PluginSettings, SettingSpec, Snowflake,
    Timestamp,
};

use crate::{exported_file, refusal, target::UNAVAILABLE};

const PLUGIN_ID: &str = "export-messages";
const EXPORT_MESSAGE: &str = "Export Message";
const EXPORT_FRIENDS: &str = "export-friends";
const FORMAT_SETTING: &str = "format";
const JSON_FORMAT: &str = "json";
const TEXT_FORMAT: &str = "text";
const FORMAT_OPTIONS: &[(&str, &str)] = &[(JSON_FORMAT, "JSON"), (TEXT_FORMAT, "Text")];
const FORMATS: [Format; 2] = [Format::Json, Format::Text];
const RELATIONSHIPS_ROUTE: &str = "/users/@me/relationships";
const RELATIONSHIPS_TAG: &str = "relationships";
const MESSAGE_EXPORT_TAG: &str = "export-message";
const FRIENDS_EXPORT_TAG_PREFIX: &str = "export-friends:";
const FRIEND_TYPE: u64 = 1;
const FRIENDS_EXPORT_VERSION: u64 = 1;
const PRIVACY_NOTE: &str =
    "-# This file is not encrypted, holds other people's data, and stays until you delete it.";

static META: PluginMeta = PluginMeta {
    id: PLUGIN_ID,
    name: "Export Messages",
    description: "Adds Export Message to the Apps menu and /export-friends, saving a message or your friends list into vibecord's data folder.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    settings: &[SettingSpec::choice(
        FORMAT_SETTING,
        "Format for Export Message.",
        JSON_FORMAT,
        FORMAT_OPTIONS,
    )],
    message_commands: &[MessageCommand {
        name: EXPORT_MESSAGE,
        description: "Save this message to a file in vibecord's data folder.",
        icon: None,
    }],
    chat_commands: &[ChatCommand {
        name: EXPORT_FRIENDS,
        description: "Save your friends list to a JSON file in vibecord's data folder",
        options: &[],
    }],
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Format {
    #[default]
    Json,
    Text,
}

#[derive(Default)]
pub struct ExportMessages {
    format: Format,
}

struct Friend {
    id: Snowflake,
    username: String,
    global_name: Option<String>,
    nickname: Option<String>,
    since: Option<String>,
}

fn format_utc(moment: Timestamp) -> String {
    jiff::Timestamp::from_millisecond(moment.unix_millis).map_or_else(
        |_| moment.unix_millis.to_string(),
        |timestamp| timestamp.strftime("%Y-%m-%d %H:%M:%S UTC").to_string(),
    )
}

fn format_author(message: &Value) -> String {
    let Some(author) = message.get("author") else {
        return "Unknown".to_owned();
    };
    let username = author
        .get("username")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty());
    let global_name = author
        .get("global_name")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty());
    let id = Snowflake::field(author, "id");

    let name = match (global_name, username) {
        (Some(display), Some(user)) if display != user => format!("{display} ({user})"),
        (Some(display), _) => display.to_owned(),
        (None, Some(user)) => user.to_owned(),
        (None, None) => "Unknown".to_owned(),
    };

    match id {
        Some(id) => format!("{name} ({id})"),
        None => name,
    }
}

fn format_message_text(message: &Value, id: Snowflake) -> String {
    let sent = message
        .get("timestamp")
        .and_then(Value::as_str)
        .and_then(Timestamp::parse_iso8601)
        .unwrap_or_else(|| id.created_at());
    let content = message
        .get("content")
        .and_then(Value::as_str)
        .unwrap_or_default();

    let mut lines = vec![
        format!("Author: {}", format_author(message)),
        format!("Sent: {}", format_utc(sent)),
    ];

    if !content.is_empty() {
        lines.push(String::new());
        lines.push(content.to_owned());
    }

    let mut extras = Vec::new();

    if let Some(attachments) = message.get("attachments").and_then(Value::as_array) {
        for attachment in attachments {
            let name = attachment
                .get("filename")
                .and_then(Value::as_str)
                .filter(|value| !value.is_empty())
                .unwrap_or("attachment");
            let url = attachment
                .get("url")
                .and_then(Value::as_str)
                .unwrap_or_default();

            if url.is_empty() {
                extras.push(format!("Attachment: {name}"));
            } else {
                extras.push(format!("Attachment: {name} ({url})"));
            }
        }
    }

    if let Some(embeds) = message.get("embeds").and_then(Value::as_array) {
        for embed in embeds {
            let title = embed
                .get("title")
                .and_then(Value::as_str)
                .filter(|value| !value.is_empty());

            match title {
                Some(title) => extras.push(format!("Embed: {title}")),
                None => extras.push("Embed".to_owned()),
            }
        }
    }

    if let Some(stickers) = message
        .get("sticker_items")
        .or_else(|| message.get("stickers"))
        .and_then(Value::as_array)
    {
        for sticker in stickers {
            let name = sticker
                .get("name")
                .and_then(Value::as_str)
                .filter(|value| !value.is_empty());

            match name {
                Some(name) => extras.push(format!("Sticker: {name}")),
                None => extras.push("Sticker".to_owned()),
            }
        }
    }

    if !extras.is_empty() {
        lines.push(String::new());
        lines.extend(extras);
    }

    let mut output = lines.join("\n");

    output.push('\n');
    output
}

fn parse_friends(relationships: &[Value]) -> Vec<Friend> {
    let mut friends: Vec<Friend> = relationships
        .iter()
        .filter(|entry| entry.get("type").and_then(Value::as_u64) == Some(FRIEND_TYPE))
        .filter_map(|entry| {
            let user = entry.get("user");
            let id = Snowflake::field(entry, "id")
                .or_else(|| user.and_then(|user| Snowflake::field(user, "id")))?;
            let username = user
                .and_then(|user| user.get("username"))
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let global_name = user
                .and_then(|user| user.get("global_name"))
                .and_then(Value::as_str)
                .map(str::to_owned);
            let nickname = entry
                .get("nickname")
                .and_then(Value::as_str)
                .map(str::to_owned);
            let since = entry
                .get("since")
                .and_then(Value::as_str)
                .map(str::to_owned);

            Some(Friend {
                id,
                username,
                global_name,
                nickname,
                since,
            })
        })
        .collect();

    friends.sort_by(|left, right| {
        left.username
            .to_ascii_lowercase()
            .cmp(&right.username.to_ascii_lowercase())
            .then_with(|| left.username.cmp(&right.username))
            .then_with(|| left.id.cmp(&right.id))
    });

    friends
}

fn friends_payload(friends: &[Friend]) -> Vec<u8> {
    let entries: Vec<Value> = friends
        .iter()
        .map(|friend| {
            json!({
                "id": friend.id.json(),
                "username": friend.username,
                "global_name": friend.global_name,
                "nickname": friend.nickname,
                "since": friend.since,
            })
        })
        .collect();
    let document = json!({
        "version": FRIENDS_EXPORT_VERSION,
        "friends": entries,
    });

    serde_json::to_vec_pretty(&document).unwrap_or_default()
}

fn plural<'a>(count: usize, singular: &'a str, plural: &'a str) -> &'a str {
    if count == 1 { singular } else { plural }
}

impl Plugin for ExportMessages {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn configure(&mut self, settings: &PluginSettings) {
        self.format = FORMATS[settings.choice_index(FORMAT_SETTING)];
    }

    fn on_message_command(
        &mut self,
        context: HookContext<'_>,
        invocation: &MessageInvocation<'_>,
    ) -> CommandReply {
        let Some(message) = invocation.message else {
            return CommandReply::text(UNAVAILABLE);
        };
        let id = Snowflake::field(message, "id").unwrap_or(invocation.message_id);
        let prefix = format!("message-{id}");

        let fetch = match self.format {
            Format::Json => {
                let file = exported_file::file_name(&prefix, context.now, "json");
                let data = serde_json::to_vec_pretty(message).unwrap_or_default();

                exported_file::write_json(file, data, MESSAGE_EXPORT_TAG)
            }

            Format::Text => {
                let file = exported_file::file_name(&prefix, context.now, "txt");
                let data = format_message_text(message, id).into_bytes();

                exported_file::write_text(file, data, MESSAGE_EXPORT_TAG)
            }
        };

        CommandReply::fetching(vec![fetch])
    }

    fn on_chat_command(
        &mut self,
        _context: HookContext<'_>,
        _invocation: &ChatInvocation<'_>,
    ) -> CommandReply {
        CommandReply::fetching(vec![
            Fetch::discord(Method::GET, RELATIONSHIPS_ROUTE).tagged(RELATIONSHIPS_TAG),
        ])
    }

    fn on_fetched(
        &mut self,
        context: HookContext<'_>,
        _invocation: Invocation<'_>,
        fetched: &[Fetched],
    ) -> CommandReply {
        if let Some(item) = Fetched::tagged(fetched, MESSAGE_EXPORT_TAG) {
            return CommandReply::text(exported_file::outcome(item).answer(
                PLUGIN_ID,
                "the message",
                |path| {
                    format!(
                        "Exported message to `{path}` in vibecord's data folder.\n{PRIVACY_NOTE}"
                    )
                },
            ));
        }

        if let Some(item) = Fetched::tagged(fetched, RELATIONSHIPS_TAG) {
            if let Some(problem) = refusal::of(item) {
                return CommandReply::text(format!(
                    "Discord did not send your friends list: {problem}"
                ));
            }

            let Some(relationships) = item
                .success_json()
                .and_then(|value| value.as_array().cloned())
            else {
                return CommandReply::text("Discord did not send a readable friends list.");
            };
            let friends = parse_friends(&relationships);

            if friends.is_empty() {
                return CommandReply::text("You have no friends to export.");
            }

            let file = exported_file::file_name("friends", context.now, "json");
            let data = friends_payload(&friends);
            let tag = format!("{FRIENDS_EXPORT_TAG_PREFIX}{}", friends.len());

            return CommandReply::fetching(vec![exported_file::write_json(file, data, tag)]);
        }

        if let Some(item) = fetched
            .iter()
            .find(|item| item.fetch.tag.starts_with(FRIENDS_EXPORT_TAG_PREFIX))
        {
            let count = item
                .fetch
                .tag
                .strip_prefix(FRIENDS_EXPORT_TAG_PREFIX)
                .and_then(|value| value.parse().ok())
                .unwrap_or(0);

            return CommandReply::text(exported_file::outcome(item).answer(
                PLUGIN_ID,
                "your friends list",
                |path| {
                    format!(
                        "Exported {count} {} to `{path}` in vibecord's data folder.\n{PRIVACY_NOTE}",
                        plural(count, "friend", "friends")
                    )
                },
            ));
        }

        CommandReply::default()
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use vibecord_plugin_api::{FetchError, FetchResponse, FetchTarget, Session};

    use super::*;
    use crate::testing::{NOW, configured, context, fetched};

    fn message_invocation(message: Option<&Value>) -> MessageInvocation<'_> {
        MessageInvocation {
            command: EXPORT_MESSAGE,
            message_id: Snowflake(42),
            channel_id: Snowflake(2),
            guild_id: Some(Snowflake(3)),
            message,
        }
    }

    fn chat_invocation() -> ChatInvocation<'static> {
        ChatInvocation {
            command: EXPORT_FRIENDS,
            channel_id: Snowflake(2),
            guild_id: None,
            options: &[],
        }
    }

    fn json_fetched(fetch: Fetch, status: u16, body: Value) -> Fetched {
        Fetched {
            fetch,
            result: Ok(FetchResponse {
                status,
                content_type: Some(exported_file::JSON_CONTENT_TYPE.to_owned()),
                body: body.to_string().into_bytes(),
            }),
        }
    }

    #[test]
    fn format_options_match_table() {
        assert_eq!(FORMAT_OPTIONS.len(), FORMATS.len());
    }

    #[test]
    fn exports_message_as_pretty_json() {
        let mut plugin = ExportMessages::default();
        let session = Session::default();
        let message = json!({
            "id": "123456789",
            "author": { "id": "7", "username": "alice" },
            "content": "hello world",
        });

        let first =
            plugin.on_message_command(context(&session), &message_invocation(Some(&message)));
        let fetch = first.fetches[0].clone();
        let expected_name = format!("message-123456789-{}.json", NOW.unix_millis);

        assert_eq!(fetch.method, Method::PUT);
        assert_eq!(
            fetch.target,
            FetchTarget::Stored {
                key: expected_name.clone()
            }
        );

        let written = std::str::from_utf8(&fetch.raw.as_ref().unwrap().data).unwrap();
        let parsed: Value = serde_json::from_str(written).unwrap();

        assert_eq!(parsed, message);
        assert!(written.contains('\n'));

        let reply = plugin.on_fetched(
            context(&session),
            Invocation::Message(message_invocation(Some(&message))),
            &[fetched(fetch, 204)],
        );

        assert!(
            reply
                .content
                .contains(&format!("plugins/export-messages/{expected_name}"))
        );
        assert!(reply.content.contains("not encrypted"));
        assert!(reply.content.contains("other people's data"));
        assert!(reply.content.contains("until you delete it"));
    }

    #[test]
    fn exports_message_as_text_with_attachments_embeds_and_stickers() {
        let mut plugin = configured(ExportMessages::default(), json!({ "format": "text" }));
        let session = Session::default();
        let message = json!({
            "id": "99",
            "author": { "id": "7", "username": "alice", "global_name": "Alice" },
            "timestamp": "2025-12-10T21:33:20.000000+00:00",
            "content": "look at this",
            "attachments": [
                { "filename": "pic.png", "url": "https://cdn.example/pic.png" },
                { "filename": "notes.txt", "url": "https://cdn.example/notes.txt" },
            ],
            "embeds": [
                { "title": "Release Notes" },
                { "description": "no title" },
            ],
            "sticker_items": [
                { "id": "1", "name": "Wave" },
            ],
        });

        let first =
            plugin.on_message_command(context(&session), &message_invocation(Some(&message)));
        let fetch = first.fetches[0].clone();
        let expected_name = format!("message-99-{}.txt", NOW.unix_millis);

        assert_eq!(fetch.target, FetchTarget::Stored { key: expected_name });

        let text = std::str::from_utf8(&fetch.raw.as_ref().unwrap().data).unwrap();

        assert_eq!(
            text,
            "Author: Alice (alice) (7)\n\
             Sent: 2025-12-10 21:33:20 UTC\n\
             \n\
             look at this\n\
             \n\
             Attachment: pic.png (https://cdn.example/pic.png)\n\
             Attachment: notes.txt (https://cdn.example/notes.txt)\n\
             Embed: Release Notes\n\
             Embed\n\
             Sticker: Wave\n"
        );
    }

    #[test]
    fn text_export_handles_message_with_no_content() {
        let mut plugin = configured(ExportMessages::default(), json!({ "format": "text" }));
        let session = Session::default();
        let message = json!({
            "id": "100",
            "author": { "id": "7", "username": "alice" },
            "timestamp": "2025-12-10T21:33:20+00:00",
            "content": "",
            "attachments": [
                { "filename": "only.png", "url": "https://cdn.example/only.png" },
            ],
        });

        let first =
            plugin.on_message_command(context(&session), &message_invocation(Some(&message)));
        let text = std::str::from_utf8(&first.fetches[0].raw.as_ref().unwrap().data).unwrap();

        assert_eq!(
            text,
            "Author: alice (7)\n\
             Sent: 2025-12-10 21:33:20 UTC\n\
             \n\
             Attachment: only.png (https://cdn.example/only.png)\n"
        );
    }

    #[test]
    fn deleted_message_answers_unavailable() {
        let mut plugin = ExportMessages::default();
        let session = Session::default();

        let reply = plugin.on_message_command(context(&session), &message_invocation(None));

        assert_eq!(reply.content, UNAVAILABLE);
        assert!(reply.fetches.is_empty());
    }

    #[test]
    fn exports_only_type_one_friends_sorted_by_username() {
        let mut plugin = ExportMessages::default();
        let session = Session::default();

        let first = plugin.on_chat_command(context(&session), &chat_invocation());
        let relationships_fetch = first.fetches[0].clone();

        assert_eq!(
            relationships_fetch.target,
            FetchTarget::Discord {
                route: RELATIONSHIPS_ROUTE.to_owned()
            }
        );

        let relationships = json!([
            {
                "id": "20",
                "type": 1,
                "nickname": "Zed",
                "since": "2024-01-01T00:00:00+00:00",
                "user": { "id": "20", "username": "zoe", "global_name": "Zoe" }
            },
            {
                "id": "30",
                "type": 2,
                "user": { "id": "30", "username": "blocked_user" }
            },
            {
                "id": "10",
                "type": 1,
                "nickname": null,
                "since": null,
                "user": { "id": "10", "username": "Alice", "global_name": "Alice" }
            },
            {
                "id": "40",
                "type": 3,
                "user": { "id": "40", "username": "incoming" }
            }
        ]);

        let second = plugin.on_fetched(
            context(&session),
            Invocation::Chat(chat_invocation()),
            &[json_fetched(relationships_fetch, 200, relationships)],
        );
        let write_fetch = second.fetches[0].clone();
        let expected_name = format!("friends-{}.json", NOW.unix_millis);

        assert_eq!(write_fetch.method, Method::PUT);
        assert_eq!(
            write_fetch.target,
            FetchTarget::Stored {
                key: expected_name.clone()
            }
        );

        let written: Value =
            serde_json::from_slice(&write_fetch.raw.as_ref().unwrap().data).unwrap();

        assert_eq!(
            written,
            json!({
                "version": 1,
                "friends": [
                    {
                        "id": "10",
                        "username": "Alice",
                        "global_name": "Alice",
                        "nickname": null,
                        "since": null,
                    },
                    {
                        "id": "20",
                        "username": "zoe",
                        "global_name": "Zoe",
                        "nickname": "Zed",
                        "since": "2024-01-01T00:00:00+00:00",
                    },
                ]
            })
        );

        let final_reply = plugin.on_fetched(
            context(&session),
            Invocation::Chat(chat_invocation()),
            &[fetched(write_fetch, 204)],
        );

        assert!(final_reply.content.contains("Exported 2 friends"));
        assert!(
            final_reply
                .content
                .contains(&format!("plugins/export-messages/{expected_name}"))
        );
        assert!(final_reply.content.contains("not encrypted"));
    }

    #[test]
    fn refused_relationships_and_empty_friends_write_nothing() {
        let mut plugin = ExportMessages::default();
        let session = Session::default();

        let request = Fetch::discord(Method::GET, RELATIONSHIPS_ROUTE).tagged(RELATIONSHIPS_TAG);

        let refused = plugin.on_fetched(
            context(&session),
            Invocation::Chat(chat_invocation()),
            &[json_fetched(
                request.clone(),
                403,
                json!({ "message": "Missing Access" }),
            )],
        );
        let empty = plugin.on_fetched(
            context(&session),
            Invocation::Chat(chat_invocation()),
            &[json_fetched(
                request,
                200,
                json!([{ "id": "30", "type": 2, "user": { "id": "30", "username": "blocked" } }]),
            )],
        );

        assert_eq!(
            refused.content,
            "Discord did not send your friends list: Missing Access"
        );
        assert!(refused.fetches.is_empty());
        assert_eq!(empty.content, "You have no friends to export.");
        assert!(empty.fetches.is_empty());
    }

    #[test]
    fn no_file_store_and_failed_write_are_reported() {
        let mut plugin = ExportMessages::default();
        let session = Session::default();
        let message = json!({ "id": "55", "content": "hi" });

        let fetch = plugin
            .on_message_command(context(&session), &message_invocation(Some(&message)))
            .fetches
            .remove(0);

        let no_store = plugin.on_fetched(
            context(&session),
            Invocation::Message(message_invocation(Some(&message))),
            &[Fetched {
                fetch: fetch.clone(),
                result: Err(FetchError::NoFileStore),
            }],
        );
        let failed = plugin.on_fetched(
            context(&session),
            Invocation::Message(message_invocation(Some(&message))),
            &[fetched(fetch, 500)],
        );

        assert_eq!(
            no_store.content,
            "Could not export the message: no directory for plugins' files is configured."
        );
        assert!(
            failed
                .content
                .contains("Could not write `plugins/export-messages/message-55-")
        );
    }
}
