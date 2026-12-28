use std::{collections::HashMap, mem};

use http::Method;
use jiff::{civil::Time, tz::TimeZone};
use serde_json::{Value, json};
use vibecord_plugin_api::{
    ChatCommand, ChatInvocation, ChatOption, ChatOptionKind, CommandReply, Dispatch, DispatchFlow,
    Effect, Fetch, FetchError, Fetched, GatewayCommand, HookContext, Notice, Opcode, Plugin,
    PluginMeta, SendFlow, Snowflake, Timestamp, TimestampStyle,
};

use crate::{markdown, message_notice};

const SCHEDULE: &str = "schedule";
const SCHEDULED: &str = "scheduled";
const CANCEL: &str = "schedule-cancel";
const WHEN: &str = "when";
const MESSAGE: &str = "message";
const ID: &str = "id";
const STATE_VERSION: u64 = 1;
const MAX_ENTRIES: usize = 50;
const MAX_CONTENT_CHARS: usize = 2000;
const PREVIEW_CHARS: usize = 60;
const NOTICE_CHARS: usize = 200;
const MAX_LATE_MILLIS: i64 = 60 * 60 * 1000;
const MAX_AHEAD_MILLIS: i64 = 366 * 24 * 60 * 60 * 1000;
const TIMER_SLACK_MILLIS: i64 = 500;
const FIRST_RETRY_MILLIS: i64 = 5_000;
const LONGEST_RETRY_MILLIS: i64 = 5 * 60 * 1000;
const MAX_ATTEMPTS: u32 = 16;
const TITLE: &str = "Scheduled Messages";

static META: PluginMeta = PluginMeta {
    id: "scheduled-messages",
    name: "Scheduled Messages",
    description: "Sends a message as you later with /schedule; it waits on this computer and is \
                  sent while Discord runs, or at the next start if that is at most an hour late.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[],
    chat_commands: &[
        ChatCommand {
            name: SCHEDULE,
            description: "Send a message in this channel later",
            options: &[
                ChatOption {
                    name: WHEN,
                    description: "10m, 2h30m, 1d, or a time of day such as 18:30",
                    kind: ChatOptionKind::Text,
                    required: true,
                },
                ChatOption {
                    name: MESSAGE,
                    description: "The message",
                    kind: ChatOptionKind::Text,
                    required: true,
                },
            ],
        },
        ChatCommand {
            name: SCHEDULED,
            description: "List your scheduled messages",
            options: &[],
        },
        ChatCommand {
            name: CANCEL,
            description: "Cancel a scheduled message",
            options: &[ChatOption {
                name: ID,
                description: "Its number, as /scheduled shows it",
                kind: ChatOptionKind::Integer,
                required: true,
            }],
        },
    ],
    settings: &[],
};

#[derive(Clone, Debug, PartialEq, Eq)]
struct Entry {
    id: u64,
    channel: Snowflake,
    due: Timestamp,
    content: String,
    attempts: u32,
    not_before: Timestamp,
}

impl Entry {
    fn ready_at(&self) -> i64 {
        self.due.unix_millis.max(self.not_before.unix_millis)
    }

    fn preview(&self, limit: usize) -> String {
        message_notice::clipped(&self.content, limit)
    }

    fn to_json(&self) -> Value {
        json!({
            "id": self.id,
            "channel": self.channel.json(),
            "due": self.due.unix_millis,
            "content": self.content,
        })
    }

    fn from_json(value: &Value) -> Option<Self> {
        Some(Self {
            id: value.get("id")?.as_u64()?,
            channel: Snowflake::field(value, "channel")?,
            due: Timestamp::from_unix_millis(value.get("due")?.as_i64()?),
            content: value.get("content")?.as_str()?.to_owned(),
            attempts: 0,
            not_before: Timestamp::default(),
        })
    }
}

pub struct ScheduledMessages {
    zone: TimeZone,
    entries: Vec<Entry>,
    sending: HashMap<u64, Entry>,
    next_id: u64,
    armed: Option<i64>,
    effects: Vec<Effect>,
}

impl ScheduledMessages {
    pub fn new() -> Self {
        Self::in_zone(TimeZone::system())
    }

    fn in_zone(zone: TimeZone) -> Self {
        Self {
            zone,
            entries: Vec::new(),
            sending: HashMap::new(),
            next_id: 1,
            armed: None,
            effects: Vec::new(),
        }
    }

    fn next_time_of_day(&self, now: Timestamp, time: Time) -> Option<Timestamp> {
        let now_zoned = jiff::Timestamp::from_millisecond(now.unix_millis)
            .ok()?
            .to_zoned_datetime(self.zone.clone());
        let today = now_zoned.date();

        [Some(today), today.tomorrow().ok()]
            .into_iter()
            .flatten()
            .filter_map(|date| self.zone.to_zoned_datetime(date.to_datetime(time)).ok())
            .map(|moment| Timestamp::from_unix_millis(moment.timestamp().as_millisecond()))
            .find(|moment| moment.unix_millis > now.unix_millis)
    }

    fn when(&self, text: &str, now: Timestamp) -> Option<Timestamp> {
        let text = text.trim();

        if let Some((hour, minute)) = text.split_once(':') {
            let digits = |part: &str, lengths: std::ops::RangeInclusive<usize>| {
                (lengths.contains(&part.len()) && part.bytes().all(|b| b.is_ascii_digit()))
                    .then(|| part.parse::<i8>().ok())
                    .flatten()
            };
            let time = Time::new(digits(hour, 1..=2)?, digits(minute, 2..=2)?, 0, 0).ok()?;

            return self.next_time_of_day(now, time);
        }

        let ahead = duration_millis(text)?;

        (ahead <= MAX_AHEAD_MILLIS).then(|| Timestamp::from_unix_millis(now.unix_millis + ahead))
    }

    fn save(&mut self) {
        self.effects.push(Effect::Save(json!({
            "version": STATE_VERSION,
            "next_id": self.next_id,
            "messages": self.entries.iter().map(Entry::to_json).collect::<Vec<_>>(),
        })));
    }

    fn notify(&mut self, body: String) {
        self.effects.push(Effect::Notify(Notice::new(TITLE, body)));
    }

    fn send_due(&mut self, now: Timestamp) {
        let horizon = now.unix_millis + TIMER_SLACK_MILLIS;
        let (due, waiting): (Vec<Entry>, Vec<Entry>) = mem::take(&mut self.entries)
            .into_iter()
            .partition(|entry| entry.ready_at() <= horizon);

        self.entries = waiting;

        if due.is_empty() {
            return;
        }

        self.save();

        for entry in due {
            if now.unix_millis - entry.due.unix_millis > MAX_LATE_MILLIS {
                self.notify(format!(
                    "Not sent, more than an hour late: {}",
                    entry.preview(NOTICE_CHARS)
                ));

                continue;
            }

            self.effects.push(Effect::Fetch(vec![
                Fetch::discord(
                    Method::POST,
                    format!("/channels/{}/messages", entry.channel),
                )
                .json(json!({ "content": entry.content }))
                .tagged(entry.id.to_string()),
            ]));
            self.sending.insert(entry.id, entry);
        }
    }

    fn arm(&mut self, now: Timestamp) {
        if self
            .armed
            .is_some_and(|armed| armed <= now.unix_millis + TIMER_SLACK_MILLIS)
        {
            self.armed = None;
        }

        let Some(earliest) = self.entries.iter().map(Entry::ready_at).min() else {
            return;
        };

        if self.armed.is_some_and(|armed| armed <= earliest) {
            return;
        }

        self.armed = Some(earliest);
        self.effects.push(Effect::Timer {
            after_millis: u64::try_from(earliest - now.unix_millis)
                .unwrap_or_default()
                .max(1),
        });
    }

    fn tick(&mut self, now: Timestamp) {
        self.send_due(now);
        self.arm(now);
    }

    fn schedule(&mut self, context: HookContext<'_>, invocation: &ChatInvocation<'_>) -> String {
        let content = invocation.text(MESSAGE).unwrap_or_default().to_owned();

        if content.trim().is_empty() || content.chars().count() > MAX_CONTENT_CHARS {
            return format!("A message has 1 to {MAX_CONTENT_CHARS} characters.");
        }

        let Some(due) = self.when(invocation.text(WHEN).unwrap_or_default(), context.now) else {
            return "Say when as a duration (10m, 2h30m, 1d, at most a year) or a time of day \
                    (18:30)."
                .to_owned();
        };

        if self.entries.len() >= MAX_ENTRIES {
            return format!("At most {MAX_ENTRIES} messages can wait; cancel one first.");
        }

        let id = self.next_id;

        self.next_id += 1;
        self.entries.push(Entry {
            id,
            channel: invocation.channel_id,
            due,
            content,
            attempts: 0,
            not_before: Timestamp::default(),
        });
        self.save();
        self.arm(context.now);

        format!(
            "Message `{id}` will be sent {}.",
            due.markdown(TimestampStyle::Relative)
        )
    }

    fn list(&self) -> String {
        if self.entries.is_empty() {
            return "Nothing is scheduled.".to_owned();
        }

        let mut entries: Vec<&Entry> = self.entries.iter().collect();

        entries.sort_by_key(|entry| (entry.due, entry.id));

        entries
            .into_iter()
            .map(|entry| {
                let flat = entry.preview(PREVIEW_CHARS).replace('\n', " ");

                format!(
                    "`{}` {} in <#{}>: {}",
                    entry.id,
                    entry.due.markdown(TimestampStyle::ShortDateTime),
                    entry.channel,
                    markdown::escape_fences(&flat)
                )
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn cancel(&mut self, invocation: &ChatInvocation<'_>) -> String {
        let wanted = invocation.integer(ID).and_then(|id| u64::try_from(id).ok());
        let Some(index) = self
            .entries
            .iter()
            .position(|entry| Some(entry.id) == wanted)
        else {
            return "No scheduled message has that number; see /scheduled.".to_owned();
        };

        let removed = self.entries.remove(index);

        self.save();

        format!("Cancelled message `{}`.", removed.id)
    }

    fn settle(&mut self, now: Timestamp, fetched: &Fetched) {
        let Some(mut entry) = fetched
            .fetch
            .tag
            .parse()
            .ok()
            .and_then(|id: u64| self.sending.remove(&id))
        else {
            return;
        };

        let failure = match &fetched.result {
            Ok(response) if response.is_success() => return,
            Ok(response) => format!("Not sent, Discord refused it (HTTP {})", response.status),

            Err(FetchError::NoDiscordSession | FetchError::Connect { .. })
                if entry.attempts < MAX_ATTEMPTS =>
            {
                let delay = FIRST_RETRY_MILLIS
                    .saturating_mul(1 << entry.attempts.min(10))
                    .min(LONGEST_RETRY_MILLIS);

                entry.attempts += 1;
                entry.not_before = Timestamp::from_unix_millis(now.unix_millis + delay);
                self.entries.push(entry);
                self.save();

                return;
            }

            Err(error @ (FetchError::TimedOut { .. } | FetchError::Exchange { .. })) => {
                format!("It may not have been sent, {error}")
            }

            Err(error) => format!("Not sent, {error}"),
        };

        self.notify(format!("{failure}: {}", entry.preview(NOTICE_CHARS)));
    }
}

fn duration_millis(text: &str) -> Option<i64> {
    let mut total: i64 = 0;
    let mut digits = String::new();

    for character in text.chars().filter(|character| !character.is_whitespace()) {
        if character.is_ascii_digit() {
            digits.push(character);
            continue;
        }

        let unit: i64 = match character.to_ascii_lowercase() {
            's' => 1_000,
            'm' => 60_000,
            'h' => 3_600_000,
            'd' => 86_400_000,
            _ => return None,
        };
        let count: i64 = mem::take(&mut digits).parse().ok()?;

        total = total.checked_add(count.checked_mul(unit)?)?;
    }

    (digits.is_empty() && total > 0).then_some(total)
}

impl Default for ScheduledMessages {
    fn default() -> Self {
        Self::new()
    }
}

impl Plugin for ScheduledMessages {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn restore(&mut self, saved: &Value) {
        if saved.get("version").and_then(Value::as_u64) != Some(STATE_VERSION) {
            return;
        }

        self.entries = saved
            .get("messages")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Entry::from_json)
            .take(MAX_ENTRIES)
            .collect();

        let past_every_entry = self.entries.iter().map(|entry| entry.id + 1).max();

        self.next_id = saved
            .get("next_id")
            .and_then(Value::as_u64)
            .into_iter()
            .chain(past_every_entry)
            .max()
            .unwrap_or(1);
    }

    fn take_effects(&mut self) -> Vec<Effect> {
        mem::take(&mut self.effects)
    }

    fn wants_dispatch(&self, name: &str) -> bool {
        !self.entries.is_empty() && matches!(name, "READY" | "RESUMED")
    }

    fn on_dispatch(&mut self, context: HookContext<'_>, _event: &mut Dispatch) -> DispatchFlow {
        self.armed = None;
        self.tick(context.now);

        DispatchFlow::Forward
    }

    fn wants_command(&self, op: Opcode) -> bool {
        !self.entries.is_empty() && op == Opcode::HEARTBEAT
    }

    fn on_command(&mut self, context: HookContext<'_>, _command: &mut GatewayCommand) -> SendFlow {
        self.tick(context.now);

        SendFlow::Forward
    }

    fn on_timer(&mut self, context: HookContext<'_>) {
        self.tick(context.now);
    }

    fn on_chat_command(
        &mut self,
        context: HookContext<'_>,
        invocation: &ChatInvocation<'_>,
    ) -> CommandReply {
        CommandReply::text(match invocation.command {
            SCHEDULE => self.schedule(context, invocation),
            CANCEL => self.cancel(invocation),
            _ => self.list(),
        })
    }

    fn on_background_fetched(
        &mut self,
        context: HookContext<'_>,
        fetched: &[Fetched],
    ) -> Vec<Dispatch> {
        for result in fetched {
            self.settle(context.now, result);
        }

        self.arm(context.now);

        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use vibecord_plugin_api::{FetchTarget, Session};

    use super::*;
    use crate::testing::{NOW, Queued, fetched, queued};

    fn berlin() -> ScheduledMessages {
        let zone =
            TimeZone::get("Europe/Berlin").unwrap_or_else(|_| TimeZone::fixed(jiff::tz::offset(1)));

        ScheduledMessages::in_zone(zone)
    }

    fn later(millis: i64) -> Timestamp {
        Timestamp::from_unix_millis(NOW.unix_millis + millis)
    }

    fn at(session: &Session, millis: i64) -> HookContext<'_> {
        HookContext {
            session,
            now: later(millis),
        }
    }

    fn run(plugin: &mut ScheduledMessages, command: &str, options: &[(&str, Value)]) -> String {
        let session = Session::default();
        let options: Vec<(String, Value)> = options
            .iter()
            .map(|(name, value)| ((*name).to_owned(), value.clone()))
            .collect();
        let invocation = ChatInvocation {
            command,
            channel_id: Snowflake(50),
            guild_id: None,
            options: &options,
        };

        plugin.on_chat_command(at(&session, 0), &invocation).content
    }

    fn schedule(plugin: &mut ScheduledMessages, when: &str, message: &str) -> Queued {
        run(
            plugin,
            SCHEDULE,
            &[(WHEN, json!(when)), (MESSAGE, json!(message))],
        );

        queued(plugin)
    }

    fn timer(plugin: &mut ScheduledMessages, millis: i64) -> Queued {
        let session = Session::default();

        plugin.on_timer(at(&session, millis));

        queued(plugin)
    }

    fn answer(plugin: &mut ScheduledMessages, millis: i64, result: Fetched) -> Queued {
        let session = Session::default();

        plugin.on_background_fetched(at(&session, millis), &[result]);

        queued(plugin)
    }

    fn relaunched(saved: &Value) -> ScheduledMessages {
        let mut plugin = berlin();

        plugin.restore(saved);

        plugin
    }

    fn ready(plugin: &mut ScheduledMessages, millis: i64) -> Queued {
        let session = Session::default();

        plugin.on_dispatch(
            at(&session, millis),
            &mut Dispatch::new("READY", None, json!({})),
        );

        queued(plugin)
    }

    #[test]
    fn durations_and_times_of_day_are_read() {
        let plugin = berlin();
        let in_millis = |text| {
            plugin
                .when(text, NOW)
                .map(|moment| moment.unix_millis - NOW.unix_millis)
        };
        let tonight = plugin.when("23:59", NOW).unwrap().unix_millis - NOW.unix_millis;
        let midnight = plugin.when("0:00", NOW).unwrap().unix_millis - NOW.unix_millis;

        assert_eq!(in_millis("10m"), Some(600_000));
        assert_eq!(in_millis("2h30m"), Some(9_000_000));
        assert_eq!(in_millis("1D"), Some(86_400_000));

        assert!(tonight > 0 && tonight <= 86_400_000);
        assert!(midnight > 0 && midnight <= 86_400_000);

        for broken in [
            "", "10", "m", "0m", "10x", "25:00", "18:3", "999999d", "-1m",
        ] {
            assert_eq!(in_millis(broken), None, "{broken}");
        }
    }

    #[test]
    fn a_message_is_sent_on_time_after_leaving_the_saved_state() {
        let mut plugin = berlin();

        let scheduled = schedule(&mut plugin, "1m", "hello");

        assert_eq!(scheduled.timers, [60_000]);
        assert!(timer(&mut plugin, 30_000).is_empty());

        plugin.armed = None;

        let session = Session::default();

        plugin.on_timer(at(&session, 60_000));

        let effects = plugin.take_effects();

        assert!(matches!(effects[0], Effect::Save(_)));
        assert!(matches!(effects[1], Effect::Fetch(_)));

        let sent = Queued::of(effects);

        assert_eq!(sent.saves[0]["messages"], json!([]));
        assert_eq!(
            sent.fetches[0].target,
            FetchTarget::Discord {
                route: "/channels/50/messages".into()
            }
        );
        assert_eq!(sent.fetches[0].body, Some(json!({ "content": "hello" })));
        assert!(timer(&mut plugin, 90_000).is_empty());
        assert!(answer(&mut plugin, 61_000, fetched(sent.fetches[0].clone(), 200)).is_empty());
    }

    #[test]
    fn it_survives_a_relaunch_and_is_dropped_when_over_an_hour_late() {
        let mut plugin = berlin();

        let saved = schedule(&mut plugin, "1m", "hello").saves.pop().unwrap();

        let mut early = relaunched(&saved);

        let armed = ready(&mut early, 10_000);

        assert_eq!(armed.timers, [50_000]);
        assert!(armed.fetches.is_empty());

        let mut late = relaunched(&saved);

        let sent = ready(&mut late, 60_000 + MAX_LATE_MILLIS);

        assert_eq!(sent.fetches.len(), 1);

        let mut too_late = relaunched(&saved);

        let dropped = ready(&mut too_late, 60_001 + MAX_LATE_MILLIS);

        assert!(dropped.fetches.is_empty());
        assert_eq!(dropped.saves[0]["messages"], json!([]));
        assert!(dropped.notices[0].body.ends_with("hello"));
    }

    #[test]
    fn without_a_session_it_is_retried_with_backoff_and_a_refusal_is_told() {
        let mut plugin = berlin();

        schedule(&mut plugin, "1s", "hello");

        let first = timer(&mut plugin, 1_000).fetches.remove(0);
        let offline = |fetch| Fetched {
            fetch,
            result: Err(FetchError::NoDiscordSession),
        };

        let retried = answer(&mut plugin, 1_000, offline(first));

        assert_eq!(retried.saves[0]["messages"][0]["content"], "hello");
        assert_eq!(retried.timers, [5_000]);

        let second = timer(&mut plugin, 6_000).fetches.remove(0);
        let again = answer(&mut plugin, 6_000, offline(second));

        assert_eq!(again.timers, [10_000]);

        let third = timer(&mut plugin, 16_000).fetches.remove(0);
        let refused = answer(&mut plugin, 16_000, fetched(third, 403));

        assert_eq!(
            refused.notice_bodies(),
            ["Not sent, Discord refused it (HTTP 403): hello"]
        );
        assert!(plugin.entries.is_empty());
    }

    #[test]
    fn a_timer_lost_to_a_restart_is_armed_again_by_the_heartbeat() {
        let mut plugin = berlin();
        let session = Session::default();
        let mut heartbeat = GatewayCommand {
            op: Opcode::HEARTBEAT,
            data: json!(1),
        };

        let saved = schedule(&mut plugin, "10m", "hello").saves.pop().unwrap();
        let mut later_on = relaunched(&saved);

        assert!(later_on.wants_command(Opcode::HEARTBEAT));

        later_on.on_command(at(&session, 60_000), &mut heartbeat);

        assert_eq!(queued(&mut later_on).timers, [540_000]);

        later_on.on_command(at(&session, 100_000), &mut heartbeat);

        assert!(queued(&mut later_on).is_empty());
    }

    #[test]
    fn messages_are_listed_cancelled_and_bounded() {
        let mut plugin = berlin();

        schedule(&mut plugin, "2m", "second");
        schedule(&mut plugin, "1m", "first\nline");

        let listed = run(&mut plugin, SCHEDULED, &[]);

        assert!(listed.find("first line").unwrap() < listed.find("second").unwrap());
        assert_eq!(
            run(&mut plugin, CANCEL, &[(ID, json!(1))]),
            "Cancelled message `1`."
        );
        assert!(run(&mut plugin, CANCEL, &[(ID, json!(1))]).starts_with("No scheduled"));

        for _ in 0..MAX_ENTRIES {
            schedule(&mut plugin, "1h", "x");
        }

        assert!(
            run(
                &mut plugin,
                SCHEDULE,
                &[(WHEN, json!("1h")), (MESSAGE, json!("x"))]
            )
            .starts_with("At most")
        );
        assert_eq!(plugin.entries.len(), MAX_ENTRIES);
    }

    #[test]
    fn unknown_saved_shapes_start_empty() {
        for saved in [
            json!({ "version": 2, "messages": [] }),
            json!({ "version": 1, "messages": [{ "id": 1 }, 5] }),
            json!([1]),
        ] {
            assert!(relaunched(&saved).entries.is_empty());
        }
    }
}
