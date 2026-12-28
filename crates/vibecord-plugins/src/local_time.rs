use std::str::FromStr;

use jiff::tz::{Offset, TimeZone};
use serde_json::{Map, Value, json};
use vibecord_plugin_api::{
    ChatCommand, ChatInvocation, ChatOption, ChatOptionKind, CommandReply, Effect, HookContext,
    MessageCommand, MessageInvocation, Plugin, PluginMeta, Snowflake, Timestamp,
};

use crate::{bounded::Bounded, target};

const LOCAL_TIME: &str = "Local Time";
const SET_TIMEZONE: &str = "set-timezone";
const USER: &str = "user";
const ZONE: &str = "zone";
const STATE_VERSION: u64 = 1;
const MAX_USERS: usize = 500;
const MAX_ZONE_CHARS: usize = 64;
const FORGET: &[&str] = &["none", "off", "clear"];
const EARLIEST_OFFSET_MINUTES: i32 = -12 * 60;
const LATEST_OFFSET_MINUTES: i32 = 14 * 60;
const UNKNOWN_ZONE: &str = "Give a UTC offset such as `+02:00` or `UTC-5`, or a name such as `Europe/Berlin` (names need the system's time zone data, which Windows does not have).";

static META: PluginMeta = PluginMeta {
    id: "local-time",
    name: "Local Time",
    description: "Adds Local Time to the Apps menu and /set-timezone: the time where the author is, from the zone you set for them.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[MessageCommand {
        name: LOCAL_TIME,
        description: "Says what time it is for the author.",
        icon: None,
    }],
    chat_commands: &[ChatCommand {
        name: SET_TIMEZONE,
        description: "Set the time zone of a user",
        options: &[
            ChatOption {
                name: USER,
                description: "Whose time zone",
                kind: ChatOptionKind::User,
                required: true,
            },
            ChatOption {
                name: ZONE,
                description: "A UTC offset, an IANA name, or `none` to forget it",
                kind: ChatOptionKind::Text,
                required: true,
            },
        ],
    }],
    settings: &[],
};

struct Zone {
    written: String,
    zone: TimeZone,
}

fn offset_minutes(text: &str) -> Option<i32> {
    let upper = text.to_ascii_uppercase();
    let prefixed = upper
        .strip_prefix("UTC")
        .or_else(|| upper.strip_prefix("GMT"));

    let rest = prefixed.unwrap_or(&upper).trim();

    if rest.is_empty() || rest == "Z" {
        return (prefixed.is_some() || rest == "Z").then_some(0);
    }

    let (sign, digits) = match rest.split_at_checked(1)? {
        ("+", digits) => (1, digits),
        ("-", digits) => (-1, digits),
        _ => return None,
    };
    let (hours, minutes) = digits.split_once(':').unwrap_or((digits, "00"));
    let number = |part: &str, lengths: std::ops::RangeInclusive<usize>| {
        (lengths.contains(&part.len()) && part.bytes().all(|byte| byte.is_ascii_digit()))
            .then(|| i32::from_str(part).ok())
            .flatten()
    };

    let hours = number(hours, 1..=2)?;
    let minutes = number(minutes, 2..=2).filter(|minutes| *minutes < 60)?;

    let total = sign * (hours * 60 + minutes);

    (EARLIEST_OFFSET_MINUTES..=LATEST_OFFSET_MINUTES)
        .contains(&total)
        .then_some(total)
}

fn offset_name(minutes: i32) -> String {
    let sign = if minutes < 0 { '-' } else { '+' };
    let minutes = minutes.abs();

    format!("UTC{sign}{:02}:{:02}", minutes / 60, minutes % 60)
}

impl Zone {
    fn parse(text: &str) -> Option<Self> {
        let text = text.trim();

        if text.is_empty() || text.len() > MAX_ZONE_CHARS {
            return None;
        }

        if let Some(minutes) = offset_minutes(text) {
            let offset = Offset::from_seconds(minutes * 60).ok()?;

            return Some(Self {
                written: offset_name(minutes),
                zone: TimeZone::fixed(offset),
            });
        }

        let plain = text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"/_-+".contains(&byte));
        let zone = TimeZone::get(text).ok().filter(|_| plain)?;
        let written = zone.iana_name().unwrap_or(text).to_owned();

        Some(Self { written, zone })
    }

    fn time_at(&self, now: Timestamp) -> Option<String> {
        let moment = jiff::Timestamp::from_millisecond(now.unix_millis)
            .ok()?
            .to_zoned_datetime(self.zone.clone());

        Some(format!(
            "**{}** ({}), {}",
            moment.strftime("%H:%M"),
            moment.strftime("%A %-d %B"),
            self.written
        ))
    }
}

pub struct LocalTime {
    zones: Bounded<Snowflake, String>,
    effects: Vec<Effect>,
}

impl Default for LocalTime {
    fn default() -> Self {
        Self {
            zones: Bounded::new(MAX_USERS),
            effects: Vec::new(),
        }
    }
}

impl LocalTime {
    fn save(&mut self) {
        let zones: Map<String, Value> = self
            .zones
            .keys()
            .filter_map(|user| Some((user.to_string(), json!(self.zones.get(user)?))))
            .collect();

        self.effects.push(Effect::Save(json!({
            "version": STATE_VERSION,
            "zones": zones,
        })));
    }

    fn set(&mut self, user: Snowflake, text: &str, now: Timestamp) -> String {
        if FORGET.contains(&text.trim().to_ascii_lowercase().as_str()) {
            self.zones.remove(&user);
            self.save();

            return format!("Forgot the time zone of <@{user}>.");
        }

        let Some(zone) = Zone::parse(text) else {
            return UNKNOWN_ZONE.to_owned();
        };
        let Some(time) = zone.time_at(now) else {
            return UNKNOWN_ZONE.to_owned();
        };

        self.zones.insert(user, zone.written);
        self.save();

        format!("Saved. It is {time} for <@{user}>.")
    }
}

impl Plugin for LocalTime {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn syncs_saved_state(&self) -> bool {
        true
    }

    fn restore(&mut self, saved: &Value) {
        if saved.get("version").and_then(Value::as_u64) != Some(STATE_VERSION) {
            return;
        }

        self.zones.clear();

        for (user, zone) in saved
            .get("zones")
            .and_then(Value::as_object)
            .into_iter()
            .flatten()
        {
            if let (Ok(user), Some(zone)) = (user.parse(), zone.as_str()) {
                self.zones.insert(user, zone.to_owned());
            }
        }
    }

    fn take_effects(&mut self) -> Vec<Effect> {
        std::mem::take(&mut self.effects)
    }

    fn on_chat_command(
        &mut self,
        context: HookContext<'_>,
        invocation: &ChatInvocation<'_>,
    ) -> CommandReply {
        let Some(user) = invocation.user(USER) else {
            return CommandReply::text("Pick a user.");
        };
        let zone = invocation.text(ZONE).unwrap_or_default();

        CommandReply::text(self.set(user, zone, context.now))
    }

    fn on_message_command(
        &mut self,
        context: HookContext<'_>,
        invocation: &MessageInvocation<'_>,
    ) -> CommandReply {
        let Some(user) = target::author_of(invocation) else {
            return CommandReply::text(target::UNAVAILABLE);
        };
        let Some(written) = self.zones.get(&user) else {
            return CommandReply::text(format!(
                "No time zone is set for <@{user}>; set one with /{SET_TIMEZONE}."
            ));
        };
        let time = Zone::parse(written).and_then(|zone| zone.time_at(context.now));

        CommandReply::text(time.map_or_else(
            || format!("The saved time zone `{written}` is not known on this machine."),
            |time| format!("It is {time} for <@{user}>."),
        ))
    }
}

#[cfg(test)]
mod tests {
    use vibecord_plugin_api::Session;

    use super::*;
    use crate::testing::{context, saved};

    fn set(plugin: &mut LocalTime, zone: &str) -> String {
        let session = Session::default();
        let options = [
            (USER.to_owned(), json!("7")),
            (ZONE.to_owned(), json!(zone)),
        ];

        plugin
            .on_chat_command(
                context(&session),
                &ChatInvocation {
                    command: SET_TIMEZONE,
                    channel_id: Snowflake(2),
                    guild_id: None,
                    options: &options,
                },
            )
            .content
    }

    fn ask(plugin: &mut LocalTime) -> String {
        let session = Session::default();
        let message = json!({ "author": { "id": "7" } });

        plugin
            .on_message_command(
                context(&session),
                &MessageInvocation {
                    command: LOCAL_TIME,
                    message_id: Snowflake(1),
                    channel_id: Snowflake(2),
                    guild_id: None,
                    message: Some(&message),
                },
            )
            .content
    }

    #[test]
    fn a_set_offset_answers_the_local_time_and_is_saved() {
        let mut plugin = LocalTime::default();

        set(&mut plugin, "utc+2");

        assert_eq!(
            ask(&mut plugin),
            "It is **22:53** (Wednesday 10 December), UTC+02:00 for <@7>."
        );

        let mut restored = LocalTime::default();

        restored.restore(&saved(&mut plugin).unwrap());

        assert_eq!(ask(&mut restored), ask(&mut plugin));

        set(&mut restored, "none");

        assert!(ask(&mut restored).starts_with("No time zone is set"));
    }

    #[test]
    fn offsets_are_read_and_nonsense_refused() {
        assert_eq!(offset_minutes("-5"), Some(-300));
        assert_eq!(offset_minutes("+05:45"), Some(345));
        assert_eq!(offset_minutes("GMT"), Some(0));
        assert_eq!(offset_minutes("Z"), Some(0));

        for refused in ["", "5", "+15", "+2:7", "+02:60", "UTC+é", "é"] {
            assert_eq!(offset_minutes(refused), None, "{refused}");
        }

        let mut plugin = LocalTime::default();

        assert_eq!(set(&mut plugin, "Nowhere/Never"), UNKNOWN_ZONE);
        assert_eq!(set(&mut plugin, "../../etc/passwd"), UNKNOWN_ZONE);
        assert!(saved(&mut plugin).is_none());
    }

    #[test]
    fn names_are_used_where_the_system_has_them() {
        if TimeZone::get("Europe/Berlin").is_err() {
            return;
        }

        let mut plugin = LocalTime::default();

        set(&mut plugin, "Europe/Berlin");

        assert!(ask(&mut plugin).contains("**21:53**"));
    }
}
