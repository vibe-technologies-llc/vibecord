use base64::{Engine, engine::general_purpose::STANDARD};
use http::Method;
use serde_json::{Value, json};
use vibecord_plugin_api::{
    ChatCommand, ChatInvocation, ChatOption, ChatOptionKind, CommandReply, Effect, Fetch, Fetched,
    HookContext, Invocation, Plugin, PluginMeta, Timestamp, TimestampStyle,
};

use crate::{
    emoji, markdown,
    protobuf::{self, Field, Writer},
    refusal,
};

const SAVE: &str = "status-save";
const SET: &str = "status-set";
const LIST: &str = "status-list";
const DELETE: &str = "status-delete";
const CLEAR: &str = "status-clear";
const NAME: &str = "name";
const TEXT: &str = "text";
const EMOJI: &str = "emoji";
const MINUTES: &str = "minutes";
const READ_TAG: &str = "read";
const WRITE_TAG: &str = "write";
const SETTINGS_ROUTE: &str = "/users/@me/settings-proto/1";
const STATUS_FIELD: u64 = 11;
const CUSTOM_STATUS_FIELD: u64 = 2;
const TEXT_FIELD: u64 = 1;
const EMOJI_ID_FIELD: u64 = 2;
const EMOJI_NAME_FIELD: u64 = 3;
const EXPIRES_FIELD: u64 = 4;
const CREATED_FIELD: u64 = 5;
const PRESETS_VERSION: u64 = 1;
const MAX_PRESETS: usize = 50;
const MAX_NAME_CHARS: usize = 32;
const MAX_TEXT_CHARS: usize = 128;
const MAX_MINUTES: i64 = 40_320;
const MILLIS_PER_MINUTE: i64 = 60_000;
const MAX_ENCODED_BYTES: usize = 4 * 1024 * 1024;
const MAX_REPLY_CHARS: usize = 3800;
const UNREADABLE: &str = "Your settings could not be read from Discord, so nothing changed.";
const UNKNOWN: &str = "There is no status by that name; see /status-list.";

static META: PluginMeta = PluginMeta {
    id: "status-presets",
    name: "Status Presets",
    description: "Saves custom statuses with /status-save and sets one again with /status-set, for as many minutes as you like; also /status-list, /status-delete and /status-clear.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[],
    chat_commands: &[
        ChatCommand {
            name: SAVE,
            description: "Save a custom status, or replace the one of that name",
            options: &[
                ChatOption {
                    name: NAME,
                    description: "Name to set it by",
                    kind: ChatOptionKind::Text,
                    required: true,
                },
                ChatOption {
                    name: TEXT,
                    description: "The status text",
                    kind: ChatOptionKind::Text,
                    required: true,
                },
                ChatOption {
                    name: EMOJI,
                    description: "An emoji to show beside it",
                    kind: ChatOptionKind::Text,
                    required: false,
                },
            ],
        },
        ChatCommand {
            name: SET,
            description: "Set a saved custom status",
            options: &[
                ChatOption {
                    name: NAME,
                    description: "The status's name",
                    kind: ChatOptionKind::Text,
                    required: true,
                },
                ChatOption {
                    name: MINUTES,
                    description: "Clear it after this many minutes, up to 40320",
                    kind: ChatOptionKind::Integer,
                    required: false,
                },
            ],
        },
        ChatCommand {
            name: LIST,
            description: "List your saved custom statuses",
            options: &[],
        },
        ChatCommand {
            name: DELETE,
            description: "Delete a saved custom status",
            options: &[ChatOption {
                name: NAME,
                description: "The status's name",
                kind: ChatOptionKind::Text,
                required: true,
            }],
        },
        ChatCommand {
            name: CLEAR,
            description: "Clear your custom status",
            options: &[],
        },
    ],
    settings: &[],
};

#[derive(Clone, Debug, PartialEq, Eq)]
enum StatusEmoji {
    Unicode(String),
    Custom { name: String, id: u64 },
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Preset {
    name: String,
    text: String,
    emoji: Option<String>,
}

#[derive(Debug, PartialEq)]
enum Rewrite {
    Changed(Vec<u8>),
    NothingToClear,
}

#[derive(Default)]
pub struct StatusPresets {
    presets: Vec<Preset>,
    pending: Vec<Effect>,
}

fn normalized_name(name: &str) -> String {
    name.trim().to_lowercase()
}

fn status_emoji(written: &str) -> Option<StatusEmoji> {
    if emojis::get(written).is_some() {
        return Some(StatusEmoji::Unicode(written.to_owned()));
    }

    let tag = written.strip_prefix('<')?.strip_suffix('>')?;
    let custom = emoji::parse_tag(tag)?;
    let id = custom.id.parse().ok().filter(|&id| id != 0)?;

    Some(StatusEmoji::Custom {
        name: custom.name,
        id,
    })
}

fn preset(name: &str, text: &str, emoji: Option<&str>) -> Result<Preset, String> {
    let name = normalized_name(name);
    let text = text.trim();
    let emoji = emoji.map(str::trim).filter(|emoji| !emoji.is_empty());

    if name.is_empty() || name.chars().count() > MAX_NAME_CHARS {
        return Err(format!(
            "A status name has 1 to {MAX_NAME_CHARS} characters."
        ));
    }

    if text.is_empty() || text.chars().count() > MAX_TEXT_CHARS {
        return Err(format!("A status holds 1 to {MAX_TEXT_CHARS} characters."));
    }

    if emoji.is_some_and(|emoji| status_emoji(emoji).is_none()) {
        return Err("The emoji has to be one emoji, typed or picked from a server.".to_owned());
    }

    Ok(Preset {
        name,
        text: text.to_owned(),
        emoji: emoji.map(str::to_owned),
    })
}

fn minutes(invocation: &ChatInvocation<'_>) -> Result<Option<i64>, String> {
    let Some(given) = invocation.option(MINUTES) else {
        return Ok(None);
    };

    given
        .as_i64()
        .filter(|minutes| (1..=MAX_MINUTES).contains(minutes))
        .map(Some)
        .ok_or_else(|| format!("Minutes go from 1 to {MAX_MINUTES}."))
}

fn expiry(now: Timestamp, minutes: i64) -> Timestamp {
    Timestamp::from_unix_millis(
        now.unix_millis
            .saturating_add(minutes.saturating_mul(MILLIS_PER_MINUTE)),
    )
}

fn custom_status(preset: &Preset, now: Timestamp, expires: Option<Timestamp>) -> Vec<u8> {
    let mut writer = Writer::default();

    writer.bytes(TEXT_FIELD, preset.text.as_bytes());

    match preset.emoji.as_deref().and_then(status_emoji) {
        Some(StatusEmoji::Unicode(name)) => writer.bytes(EMOJI_NAME_FIELD, name.as_bytes()),

        Some(StatusEmoji::Custom { name, id }) => {
            writer.fixed64(EMOJI_ID_FIELD, id);
            writer.bytes(EMOJI_NAME_FIELD, name.as_bytes());
        }

        None => {}
    }

    if let Some(expires) = expires {
        writer.fixed64(EXPIRES_FIELD, expires.unix_millis.max(0).unsigned_abs());
    }

    writer.fixed64(CREATED_FIELD, now.unix_millis.max(0).unsigned_abs());
    writer.finish()
}

fn status_fields(settings: &[u8]) -> Option<Vec<Field<'_>>> {
    let mut found = None;

    for field in protobuf::fields(settings)? {
        if field.number != STATUS_FIELD {
            continue;
        }

        let protobuf::Value::Bytes(section) = field.value else {
            return None;
        };

        found
            .get_or_insert_with(Vec::new)
            .extend(protobuf::fields(section)?);
    }

    found
}

fn rewritten(settings: &[u8], replacement: Option<&[u8]>) -> Option<Rewrite> {
    let fields = status_fields(settings)?;
    let had_custom = fields
        .iter()
        .any(|field| field.number == CUSTOM_STATUS_FIELD);

    if replacement.is_none() && !had_custom {
        return Some(Rewrite::NothingToClear);
    }

    let mut status = Writer::default();
    let mut unwritten = replacement;

    for field in &fields {
        if field.number != CUSTOM_STATUS_FIELD {
            status.copy(field);
        } else if let Some(custom) = unwritten.take() {
            status.bytes(CUSTOM_STATUS_FIELD, custom);
        }
    }

    if let Some(custom) = unwritten {
        status.bytes(CUSTOM_STATUS_FIELD, custom);
    }

    let mut message = Writer::default();

    message.bytes(STATUS_FIELD, &status.finish());

    Some(Rewrite::Changed(message.finish()))
}

fn settings_in(fetched: &Fetched) -> Option<Vec<u8>> {
    let response = fetched.success_json()?;
    let encoded = response
        .get("settings")?
        .as_str()
        .filter(|encoded| encoded.len() <= MAX_ENCODED_BYTES)?;

    STANDARD.decode(encoded).ok()
}

fn read_settings() -> CommandReply {
    CommandReply::fetching(vec![
        Fetch::discord(Method::GET, SETTINGS_ROUTE).tagged(READ_TAG),
    ])
}

fn write_settings(message: &[u8]) -> CommandReply {
    CommandReply::fetching(vec![
        Fetch::discord(Method::PATCH, SETTINGS_ROUTE)
            .json(json!({ "settings": STANDARD.encode(message) }))
            .tagged(WRITE_TAG),
    ])
}

fn listed(preset: &Preset) -> String {
    let emoji = preset
        .emoji
        .as_deref()
        .map(|emoji| format!("{emoji} "))
        .unwrap_or_default();
    let text = preset.text.replace('\n', " ");

    format!(
        "`{}` {emoji}{}",
        preset.name,
        markdown::escape_fences(&text)
    )
}

impl StatusPresets {
    fn save(&mut self) {
        self.pending.push(Effect::Save(json!({
            "version": PRESETS_VERSION,
            "presets": self.presets.iter().map(|preset| json!({
                "name": preset.name,
                "text": preset.text,
                "emoji": preset.emoji,
            })).collect::<Vec<_>>(),
        })));
    }

    fn find(&self, name: &str) -> Option<usize> {
        let wanted = normalized_name(name);

        self.presets.iter().position(|preset| preset.name == wanted)
    }

    fn named(&self, invocation: &ChatInvocation<'_>) -> Option<&Preset> {
        let index = self.find(invocation.text(NAME).unwrap_or_default())?;

        self.presets.get(index)
    }

    fn add(&mut self, invocation: &ChatInvocation<'_>) -> String {
        let added = preset(
            invocation.text(NAME).unwrap_or_default(),
            invocation.text(TEXT).unwrap_or_default(),
            invocation.text(EMOJI),
        );
        let added = match added {
            Ok(added) => added,
            Err(reason) => return reason,
        };
        let name = added.name.clone();

        let replaced = match self.find(&name) {
            Some(index) => {
                self.presets[index] = added;
                true
            }

            None if self.presets.len() >= MAX_PRESETS => {
                return format!(
                    "Status Presets keeps at most {MAX_PRESETS} statuses; delete one first."
                );
            }

            None => {
                self.presets.push(added);
                false
            }
        };

        self.save();

        if replaced {
            format!("Replaced the status `{name}`.")
        } else {
            format!("Saved the status `{name}`; set it with `/status-set {name}`.")
        }
    }

    fn delete(&mut self, invocation: &ChatInvocation<'_>) -> String {
        let Some(index) = self.find(invocation.text(NAME).unwrap_or_default()) else {
            return UNKNOWN.to_owned();
        };

        let removed = self.presets.remove(index);

        self.save();

        format!("Deleted the status `{}`.", removed.name)
    }

    fn list(&self) -> String {
        if self.presets.is_empty() {
            return "You have no saved statuses; save one with /status-save.".to_owned();
        }

        let full = self
            .presets
            .iter()
            .map(listed)
            .collect::<Vec<_>>()
            .join("\n");

        if full.chars().count() <= MAX_REPLY_CHARS {
            return full;
        }

        self.presets
            .iter()
            .map(|preset| format!("`{}`", preset.name))
            .collect::<Vec<_>>()
            .join(", ")
    }

    fn change(
        &self,
        now: Timestamp,
        invocation: &ChatInvocation<'_>,
        settings: &[u8],
    ) -> CommandReply {
        let replacement = if invocation.command == CLEAR {
            None
        } else {
            let Some(preset) = self.named(invocation) else {
                return CommandReply::text(UNKNOWN);
            };
            let expires = match minutes(invocation) {
                Ok(minutes) => minutes.map(|minutes| expiry(now, minutes)),
                Err(reason) => return CommandReply::text(reason),
            };

            Some(custom_status(preset, now, expires))
        };

        match rewritten(settings, replacement.as_deref()) {
            Some(Rewrite::Changed(message)) => write_settings(&message),
            Some(Rewrite::NothingToClear) => CommandReply::text("You have no custom status set."),
            None => CommandReply::text(UNREADABLE),
        }
    }

    fn done(&self, now: Timestamp, invocation: &ChatInvocation<'_>) -> String {
        if invocation.command == CLEAR {
            return "Cleared your custom status.".to_owned();
        }

        let name = normalized_name(invocation.text(NAME).unwrap_or_default());

        match minutes(invocation) {
            Ok(Some(minutes)) => format!(
                "Set the status `{name}`; it clears {}.",
                expiry(now, minutes).markdown(TimestampStyle::Relative)
            ),
            _ => format!("Set the status `{name}`."),
        }
    }
}

impl Plugin for StatusPresets {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn syncs_saved_state(&self) -> bool {
        true
    }

    fn restore(&mut self, saved: &Value) {
        if saved.get("version").and_then(Value::as_u64) != Some(PRESETS_VERSION) {
            return;
        }

        self.presets = saved
            .get("presets")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|saved| {
                preset(
                    saved.get("name")?.as_str()?,
                    saved.get("text")?.as_str()?,
                    saved.get("emoji").and_then(Value::as_str),
                )
                .ok()
            })
            .take(MAX_PRESETS)
            .collect();
    }

    fn take_effects(&mut self) -> Vec<Effect> {
        std::mem::take(&mut self.pending)
    }

    fn on_chat_command(
        &mut self,
        _context: HookContext<'_>,
        invocation: &ChatInvocation<'_>,
    ) -> CommandReply {
        match invocation.command {
            SAVE => CommandReply::text(self.add(invocation)),
            DELETE => CommandReply::text(self.delete(invocation)),
            LIST => CommandReply::text(self.list()),
            CLEAR => read_settings(),

            _ => {
                if self.named(invocation).is_none() {
                    return CommandReply::text(UNKNOWN);
                }

                match minutes(invocation) {
                    Ok(_) => read_settings(),
                    Err(reason) => CommandReply::text(reason),
                }
            }
        }
    }

    fn on_fetched(
        &mut self,
        context: HookContext<'_>,
        invocation: Invocation<'_>,
        fetched: &[Fetched],
    ) -> CommandReply {
        let Invocation::Chat(invocation) = invocation else {
            return CommandReply::quiet();
        };

        if let Some(written) = Fetched::tagged(fetched, WRITE_TAG) {
            return CommandReply::text(match refusal::of(written) {
                Some(reason) => format!("Discord refused, so nothing changed: {reason}"),
                None => self.done(context.now, &invocation),
            });
        }

        let Some(read) = Fetched::tagged(fetched, READ_TAG) else {
            return CommandReply::text(UNREADABLE);
        };

        match settings_in(read) {
            Some(settings) => self.change(context.now, &invocation, &settings),
            None => CommandReply::text(UNREADABLE),
        }
    }
}

#[cfg(test)]
mod tests {
    use vibecord_plugin_api::{FetchResponse, FetchTarget, Session, Snowflake};

    use super::*;
    use crate::testing::{NOW, context, queued, saved};

    const OTHER_TOP_LEVEL: &[u8] = &[0x0a, 0x02, 0x08, 0x01];
    const STATUS_TEXT: &[u8] = &[0x0a, 0x05, 0x0a, 0x03, b'd', b'n', b'd'];
    const OLD_CUSTOM: &[u8] = &[0x12, 0x05, 0x0a, 0x03, b'o', b'l', b'd'];
    const SHOW_GAME: &[u8] = &[0x1a, 0x02, 0x08, 0x01];
    const STATUS_EXPIRES: &[u8] = &[0x21, 1, 2, 3, 4, 5, 6, 7, 8];
    const UNKNOWN_VARINT: &[u8] = &[0x30, 0x81, 0x00];
    const UNKNOWN_FIXED64: &[u8] = &[0x49, 8, 7, 6, 5, 4, 3, 2, 1];
    const UNKNOWN_BYTES: &[u8] = &[0x52, 0x03, 0xff, 0x00, 0x80];
    const UNKNOWN_FIXED32: &[u8] = &[0x65, 4, 3, 2, 1];
    const AFTER_CUSTOM: &[&[u8]] = &[
        SHOW_GAME,
        STATUS_EXPIRES,
        UNKNOWN_VARINT,
        UNKNOWN_FIXED64,
        UNKNOWN_BYTES,
        UNKNOWN_FIXED32,
    ];

    fn section(number: u64, parts: &[&[u8]]) -> Vec<u8> {
        let mut writer = Writer::default();

        writer.bytes(number, &parts.concat());
        writer.finish()
    }

    fn status(custom: &[u8]) -> Vec<u8> {
        let mut parts = vec![STATUS_TEXT, custom];

        parts.extend_from_slice(AFTER_CUSTOM);
        section(STATUS_FIELD, &parts)
    }

    fn settings(custom: &[u8]) -> Vec<u8> {
        [
            OTHER_TOP_LEVEL,
            UNKNOWN_VARINT,
            UNKNOWN_FIXED64,
            UNKNOWN_BYTES,
            UNKNOWN_FIXED32,
            &status(custom),
        ]
        .concat()
    }

    fn options(given: &[(&str, Value)]) -> Vec<(String, Value)> {
        given
            .iter()
            .map(|(name, value)| ((*name).to_owned(), value.clone()))
            .collect()
    }

    fn invocation<'a>(command: &'a str, options: &'a [(String, Value)]) -> ChatInvocation<'a> {
        ChatInvocation {
            command,
            channel_id: Snowflake(50),
            guild_id: None,
            options,
        }
    }

    fn run(plugin: &mut StatusPresets, command: &str, given: &[(&str, Value)]) -> CommandReply {
        let session = Session::default();
        let options = options(given);

        plugin.on_chat_command(context(&session), &invocation(command, &options))
    }

    fn answer(
        plugin: &mut StatusPresets,
        command: &str,
        given: &[(&str, Value)],
        fetched: Fetched,
    ) -> CommandReply {
        let session = Session::default();
        let options = options(given);

        plugin.on_fetched(
            context(&session),
            Invocation::Chat(invocation(command, &options)),
            &[fetched],
        )
    }

    fn answered(tag: &str, status: u16, body: Value) -> Fetched {
        Fetched {
            fetch: Fetch::discord(Method::GET, SETTINGS_ROUTE).tagged(tag),
            result: Ok(FetchResponse {
                status,
                content_type: Some("application/json".into()),
                body: serde_json::to_vec(&body).unwrap(),
            }),
        }
    }

    fn read(settings: &[u8]) -> Fetched {
        answered(
            READ_TAG,
            200,
            json!({ "settings": STANDARD.encode(settings) }),
        )
    }

    fn written(reply: &CommandReply) -> Vec<u8> {
        let fetch = &reply.fetches[0];
        let body = fetch.body.as_ref().unwrap();

        assert_eq!(fetch.method, Method::PATCH);
        assert_eq!(fetch.tag, WRITE_TAG);
        assert_eq!(body.as_object().unwrap().len(), 1);

        STANDARD.decode(body["settings"].as_str().unwrap()).unwrap()
    }

    fn with_preset(emoji: &str) -> StatusPresets {
        let mut plugin = StatusPresets::default();

        run(
            &mut plugin,
            SAVE,
            &[
                (NAME, json!("work")),
                (TEXT, json!("busy")),
                (EMOJI, json!(emoji)),
            ],
        );

        plugin
    }

    fn timestamp_bytes(key: u8, millis: i64) -> Vec<u8> {
        [&[key][..], &millis.to_le_bytes()].concat()
    }

    #[test]
    fn statuses_are_saved_replaced_listed_and_deleted() {
        let mut plugin = StatusPresets::default();

        let first = run(
            &mut plugin,
            SAVE,
            &[(NAME, json!(" Work ")), (TEXT, json!("busy"))],
        );
        let again = run(
            &mut plugin,
            SAVE,
            &[
                (NAME, json!("work")),
                (TEXT, json!("very busy")),
                (EMOJI, json!("<a:spin:12>")),
            ],
        );
        let listed = run(&mut plugin, LIST, &[]);
        let document = saved(&mut plugin).unwrap();

        assert!(first.content.starts_with("Saved the status `work`"));
        assert_eq!(again.content, "Replaced the status `work`.");
        assert_eq!(listed.content, "`work` <a:spin:12> very busy");
        assert_eq!(
            document,
            json!({
                "version": 1,
                "presets": [{ "name": "work", "text": "very busy", "emoji": "<a:spin:12>" }],
            })
        );

        let deleted = run(&mut plugin, DELETE, &[(NAME, json!("WORK"))]);
        let empty = run(&mut plugin, LIST, &[]);

        assert_eq!(deleted.content, "Deleted the status `work`.");
        assert!(empty.content.starts_with("You have no saved statuses"));
        assert_eq!(saved(&mut plugin).unwrap()["presets"], json!([]));
    }

    #[test]
    fn limits_are_held() {
        let mut plugin = StatusPresets::default();
        let longest = "é".repeat(MAX_TEXT_CHARS);
        let refused = [
            ("n".repeat(MAX_NAME_CHARS + 1), "busy".to_owned(), ""),
            (" ".to_owned(), "busy".to_owned(), ""),
            ("a".to_owned(), "é".repeat(MAX_TEXT_CHARS + 1), ""),
            ("a".to_owned(), "  ".to_owned(), ""),
            ("a".to_owned(), "busy".to_owned(), "nope"),
            ("a".to_owned(), "busy".to_owned(), "<:x:0>"),
            ("a".to_owned(), "busy".to_owned(), "\u{1f600}\u{1f600}"),
        ];

        for (name, text, emoji) in refused {
            run(
                &mut plugin,
                SAVE,
                &[
                    (NAME, json!(name)),
                    (TEXT, json!(text)),
                    (EMOJI, json!(emoji)),
                ],
            );

            assert!(queued(&mut plugin).is_empty(), "{name} {text} {emoji}");
        }

        for index in 0..MAX_PRESETS {
            run(
                &mut plugin,
                SAVE,
                &[
                    (NAME, json!(format!("{index:0>32}"))),
                    (TEXT, json!(longest)),
                ],
            );
        }

        let over = run(
            &mut plugin,
            SAVE,
            &[(NAME, json!("extra")), (TEXT, json!("busy"))],
        );
        let listed = run(&mut plugin, LIST, &[]);

        assert!(over.content.contains("at most 50"));
        assert_eq!(plugin.presets.len(), MAX_PRESETS);
        assert!(listed.content.len() <= MAX_REPLY_CHARS);
        assert!(listed.content.contains(&format!("`{:0>32}`", 49)));
    }

    #[test]
    fn setting_replaces_only_the_custom_status_after_reading() {
        let mut plugin = with_preset("\u{1f600}");
        let given = [(NAME, json!("work")), (MINUTES, json!(90))];

        let first = run(&mut plugin, SET, &given);
        let second = answer(&mut plugin, SET, &given, read(&settings(OLD_CUSTOM)));
        let third = answer(
            &mut plugin,
            SET,
            &given,
            answered(WRITE_TAG, 200, json!({})),
        );

        let expires = NOW.unix_millis + 90 * 60_000;
        let custom = [
            &[0x0a, 4][..],
            b"busy",
            &[0x1a, 4],
            "\u{1f600}".as_bytes(),
            &timestamp_bytes(0x21, expires),
            &timestamp_bytes(0x29, NOW.unix_millis),
        ]
        .concat();

        assert_eq!(first.fetches[0].method, Method::GET);
        assert_eq!(
            first.fetches[0].target,
            FetchTarget::Discord {
                route: SETTINGS_ROUTE.into()
            }
        );
        assert_eq!(written(&second), status(&section(2, &[&custom])));
        assert_eq!(
            third.content,
            format!(
                "Set the status `work`; it clears <t:{}:R>.",
                expires.div_euclid(1000)
            )
        );
    }

    #[test]
    fn a_custom_emoji_without_minutes_never_expires_and_is_added_when_absent() {
        let mut plugin = with_preset("<:blob:258>");
        let given = [(NAME, json!("work"))];

        let reply = answer(&mut plugin, SET, &given, read(&settings(&[])));

        let custom = [
            &[0x0a, 4][..],
            b"busy",
            &[0x11, 2, 1, 0, 0, 0, 0, 0, 0],
            &[0x1a, 4],
            b"blob",
            &timestamp_bytes(0x29, NOW.unix_millis),
        ]
        .concat();
        let mut parts = vec![STATUS_TEXT];

        parts.extend_from_slice(AFTER_CUSTOM);

        let added = section(2, &[&custom]);

        parts.push(&added);

        assert_eq!(written(&reply), section(STATUS_FIELD, &parts));
    }

    #[test]
    fn clearing_removes_the_subfield_and_keeps_the_rest() {
        let mut plugin = StatusPresets::default();

        let first = run(&mut plugin, CLEAR, &[]);
        let second = answer(&mut plugin, CLEAR, &[], read(&settings(OLD_CUSTOM)));
        let third = answer(&mut plugin, CLEAR, &[], answered(WRITE_TAG, 200, json!({})));
        let unset = answer(&mut plugin, CLEAR, &[], read(&settings(&[])));

        assert_eq!(first.fetches[0].method, Method::GET);
        assert_eq!(written(&second), status(&[]));
        assert_eq!(third.content, "Cleared your custom status.");
        assert_eq!(unset.content, "You have no custom status set.");
        assert!(unset.fetches.is_empty());
    }

    #[test]
    fn refusals_change_nothing() {
        let mut plugin = with_preset("");
        let given = [(NAME, json!("work"))];

        for minutes in [0, 40_321, -1] {
            let reply = run(
                &mut plugin,
                SET,
                &[(NAME, json!("work")), (MINUTES, json!(minutes))],
            );

            assert!(reply.fetches.is_empty(), "{minutes}");
        }

        assert!(
            run(&mut plugin, SET, &[(NAME, json!("gone"))])
                .fetches
                .is_empty()
        );

        let truncated = [status(OLD_CUSTOM), vec![0x12, 9]].concat();
        let broken_status = section(STATUS_FIELD, &[&[0x0b]]);
        let varint_status = [0x58, 0x01];

        for command in [SET, CLEAR] {
            for unreadable in [
                read(OTHER_TOP_LEVEL),
                read(&truncated),
                read(&broken_status),
                read(&varint_status),
                answered(READ_TAG, 200, json!({})),
                answered(READ_TAG, 200, json!({ "settings": "!" })),
                answered(
                    READ_TAG,
                    403,
                    json!({ "settings": STANDARD.encode(settings(OLD_CUSTOM)) }),
                ),
            ] {
                let reply = answer(&mut plugin, command, &given, unreadable);

                assert_eq!(reply.content, UNREADABLE);
                assert!(reply.fetches.is_empty());
            }
        }

        let refused = answer(
            &mut plugin,
            SET,
            &given,
            answered(WRITE_TAG, 400, json!({ "message": "Nitro only" })),
        );

        assert_eq!(
            refused.content,
            "Discord refused, so nothing changed: Nitro only"
        );
    }

    #[test]
    fn the_saved_document_is_restored() {
        let mut first = with_preset("<:blob:258>");

        let document = saved(&mut first).unwrap();
        let mut second = StatusPresets::default();
        let mut newer = StatusPresets::default();

        second.restore(&document);
        newer.restore(&json!({ "version": 2, "presets": document["presets"] }));

        assert_eq!(second.presets, first.presets);
        assert!(newer.presets.is_empty());
        assert!(second.syncs_saved_state());
    }
}
