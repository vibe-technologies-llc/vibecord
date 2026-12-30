use serde_json::{Value, json};
use vibecord_control::known::message_latency;
use vibecord_plugin_api::{
    ControlRefusal, Dispatch, DispatchFlow, HookContext, Options, Plugin, PluginMeta,
    PluginSettings, RequestHead, RestResponse, SettingSpec, Snowflake,
};

use crate::{bounded::Bounded, routes};

const READY: &str = "READY";
const MESSAGE_CREATE: &str = "MESSAGE_CREATE";
const MEASURE: &str = "measure";
const THRESHOLD_MS: &str = "threshold_ms";
const IGNORE_SELF: &str = "ignore_self";
const MEASURE_OPTIONS: Options = &[
    ("sent", "Sent (message id minus nonce)"),
    ("arrived", "Arrived (receive time minus message id)"),
];
const MEASURES: [Measure; 2] = [Measure::Sent, Measure::Arrived];
const DEFAULT_THRESHOLD_MS: i64 = 2_000;
const MIN_THRESHOLD_MS: i64 = 100;
const MAX_THRESHOLD_MS: i64 = 60_000;
const MAX_SENT_LATENCY_MS: i64 = 86_400_000;
const TIMESTAMP_SHIFT: u32 = 22;
const MAX_MESSAGES: usize = 20_000;

static META: PluginMeta = PluginMeta {
    id: message_latency::ID,
    name: "Message Latency",
    description: "Shows a small mark after the author's name on messages that took long to \
                  arrive, saying how long. Sends nothing anywhere; works through the in-client \
                  layer (the message-platforms hook).",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[],
    chat_commands: &[],
    settings: &[
        SettingSpec::choice(
            MEASURE,
            "How message delay is measured.",
            "sent",
            MEASURE_OPTIONS,
        ),
        SettingSpec::integer(
            THRESHOLD_MS,
            "Shortest delay to mark, in milliseconds.",
            DEFAULT_THRESHOLD_MS,
            MIN_THRESHOLD_MS,
            MAX_THRESHOLD_MS,
        ),
        SettingSpec::bool(IGNORE_SELF, "Leave out your own messages.", false),
    ],
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Measure {
    Sent,
    Arrived,
}

#[derive(Clone, Copy, Debug)]
struct Record {
    author: Option<Snowflake>,
    sent_ms: Option<u64>,
    arrived: Option<(u64, i64)>,
}

pub struct MessageLatency {
    measure: Measure,
    threshold_ms: u64,
    ignore_self: bool,
    epoch: u64,
    session_epoch: u64,
    min_clock_offset_ms: Option<i64>,
    messages: Bounded<Snowflake, Record>,
}

impl Default for MessageLatency {
    fn default() -> Self {
        Self {
            measure: Measure::Sent,
            threshold_ms: DEFAULT_THRESHOLD_MS as u64,
            ignore_self: false,
            epoch: 1,
            session_epoch: 1,
            min_clock_offset_ms: None,
            messages: Bounded::new(MAX_MESSAGES),
        }
    }
}

fn author_of(message: &Value) -> Option<Snowflake> {
    message
        .get("author")
        .and_then(|author| Snowflake::field(author, "id"))
}

fn is_plausible_snowflake(snowflake: Snowflake) -> bool {
    (snowflake.0 >> TIMESTAMP_SHIFT) > 0
}

fn sent_latency_ms(id: Snowflake, message: &Value) -> Option<u64> {
    let nonce = Snowflake::field(message, "nonce")?;

    if !is_plausible_snowflake(id) || !is_plausible_snowflake(nonce) {
        return None;
    }

    let delta = id
        .created_at()
        .unix_millis
        .checked_sub(nonce.created_at().unix_millis)?;

    (0..=MAX_SENT_LATENCY_MS)
        .contains(&delta)
        .then(|| u64::try_from(delta).ok())
        .flatten()
}

impl MessageLatency {
    fn learn_live_message(&mut self, message: &Value, received_unix_millis: i64) {
        let Some(id) = Snowflake::field(message, "id") else {
            return;
        };

        let author = author_of(message);
        let sent_ms = sent_latency_ms(id, message);
        let arrived = is_plausible_snowflake(id)
            .then(|| received_unix_millis.checked_sub(id.created_at().unix_millis))
            .flatten();

        if let Some(raw_diff) = arrived {
            match self.min_clock_offset_ms {
                Some(smallest) if raw_diff < smallest => {
                    self.min_clock_offset_ms = Some(raw_diff);

                    if self.measure == Measure::Arrived {
                        self.epoch = self.epoch.saturating_add(1);
                    }
                }

                None => {
                    self.min_clock_offset_ms = Some(raw_diff);
                }

                Some(_) => {}
            }
        }

        let arrived_record = arrived.map(|raw_diff| (self.session_epoch, raw_diff));

        if sent_ms.is_some() || arrived_record.is_some() {
            self.messages.insert(
                id,
                Record {
                    author,
                    sent_ms,
                    arrived: arrived_record,
                },
            );
        }
    }

    fn learn_history_message(&mut self, message: &Value) {
        let Some(id) = Snowflake::field(message, "id") else {
            return;
        };

        if self.messages.contains(&id) {
            return;
        }

        let Some(sent_ms) = sent_latency_ms(id, message) else {
            return;
        };

        self.messages.insert(
            id,
            Record {
                author: author_of(message),
                sent_ms: Some(sent_ms),
                arrived: None,
            },
        );
    }

    fn latency_for(&self, id: Snowflake, own_user: Option<Snowflake>) -> Option<u64> {
        let record = self.messages.get(&id)?;

        if self.ignore_self && own_user.is_some() && record.author == own_user {
            return None;
        }

        let millis = match self.measure {
            Measure::Sent => record.sent_ms?,

            Measure::Arrived => {
                let (epoch, raw_diff) = record.arrived?;

                if epoch != self.session_epoch {
                    return None;
                }

                let offset = self.min_clock_offset_ms?;
                let corrected = raw_diff.checked_sub(offset)?;

                u64::try_from(corrected).ok()?
            }
        };

        (millis >= self.threshold_ms).then_some(millis)
    }
}

impl Plugin for MessageLatency {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn configure(&mut self, settings: &PluginSettings) {
        let measure = MEASURES[settings.choice_index(MEASURE)];
        let threshold_ms = u64::try_from(settings.integer(THRESHOLD_MS)).unwrap_or(0);
        let ignore_self = settings.bool(IGNORE_SELF);

        if measure != self.measure
            || threshold_ms != self.threshold_ms
            || ignore_self != self.ignore_self
        {
            self.measure = measure;
            self.threshold_ms = threshold_ms;
            self.ignore_self = ignore_self;
            self.epoch = self.epoch.saturating_add(1);
        }
    }

    fn wants_dispatch(&self, name: &str) -> bool {
        matches!(name, READY | MESSAGE_CREATE)
    }

    fn on_dispatch(&mut self, context: HookContext<'_>, event: &mut Dispatch) -> DispatchFlow {
        match event.name.as_str() {
            READY => {
                self.session_epoch = self.session_epoch.saturating_add(1);
                self.min_clock_offset_ms = None;
                self.epoch = self.epoch.saturating_add(1);
            }

            MESSAGE_CREATE => self.learn_live_message(&event.data, context.now.unix_millis),
            _ => {}
        }

        DispatchFlow::Forward
    }

    fn wants_response(&self, head: &RequestHead) -> bool {
        self.measure == Measure::Sent && routes::is_message_list(head)
    }

    fn on_response(
        &mut self,
        _context: HookContext<'_>,
        _head: &RequestHead,
        response: &mut RestResponse,
    ) {
        if !(200..300).contains(&response.status) {
            return;
        }

        if let Some(Value::Array(page)) = response.body.as_ref() {
            page.iter()
                .rev()
                .for_each(|message| self.learn_history_message(message));
        }
    }

    fn on_control(
        &mut self,
        context: HookContext<'_>,
        name: &str,
        _input: &Value,
    ) -> Result<Value, ControlRefusal> {
        let mut words = name.split_whitespace();

        if words.next() != Some(message_latency::LATENCY) {
            return Err(ControlRefusal::UnknownControl);
        }

        let latencies: Vec<Value> = words
            .filter_map(|word| word.parse::<Snowflake>().ok())
            .filter_map(|id| {
                let millis = self.latency_for(id, context.session.user_id)?;

                Some(json!([id.0, millis]))
            })
            .collect();

        Ok(json!({
            "epoch": self.epoch,
            "latencies": latencies,
        }))
    }
}

#[cfg(test)]
mod tests {
    use http::Method;
    use vibecord_plugin_api::{Session, Timestamp};

    use super::*;
    use crate::testing::{NOW, configured, head, reconfigure};

    fn at(session: &Session, millis: i64) -> HookContext<'_> {
        HookContext {
            session,
            now: Timestamp::from_unix_millis(millis),
        }
    }

    fn snowflake_at(millis: i64, sequence: u64) -> Snowflake {
        Snowflake::minted(Timestamp::from_unix_millis(millis), sequence)
    }

    fn send_message(plugin: &mut MessageLatency, session: &Session, now_millis: i64, data: Value) {
        let mut event = Dispatch::new(MESSAGE_CREATE, None, data);

        plugin.on_dispatch(at(session, now_millis), &mut event);
    }

    fn ask(plugin: &mut MessageLatency, session: &Session, ids: &[Snowflake]) -> Value {
        let mut question = message_latency::LATENCY.to_owned();

        for id in ids {
            question.push(' ');
            question.push_str(&id.to_string());
        }

        plugin
            .on_control(at(session, NOW.unix_millis), &question, &Value::Null)
            .unwrap()
    }

    #[test]
    fn measure_table_matches_options() {
        assert_eq!(MEASURES.len(), MEASURE_OPTIONS.len());
    }

    #[test]
    fn sent_measure_uses_id_minus_nonce_and_respects_threshold() {
        let session = Session::default();
        let mut plugin = configured(MessageLatency::default(), json!({}));

        let base = NOW.unix_millis;
        let fast_id = snowflake_at(base + 1_999, 1);
        let fast_nonce = snowflake_at(base, 1);
        let exact_id = snowflake_at(base + 2_000, 2);
        let exact_nonce = snowflake_at(base, 2);
        let slow_id = snowflake_at(base + 65_400, 3);
        let slow_nonce = snowflake_at(base, 3);

        send_message(
            &mut plugin,
            &session,
            base + 2_050,
            json!({ "id": fast_id.to_string(), "nonce": fast_nonce.to_string(), "author": { "id": "40" } }),
        );
        send_message(
            &mut plugin,
            &session,
            base + 2_050,
            json!({ "id": exact_id.to_string(), "nonce": exact_nonce.to_string(), "author": { "id": "40" } }),
        );
        send_message(
            &mut plugin,
            &session,
            base + 65_500,
            json!({ "id": slow_id.to_string(), "nonce": slow_nonce.to_string(), "author": { "id": "40" } }),
        );

        let answer = ask(&mut plugin, &session, &[fast_id, exact_id, slow_id]);

        assert_eq!(
            answer["latencies"],
            json!([[exact_id.0, 2_000], [slow_id.0, 65_400]])
        );

        let epoch_before = answer["epoch"].as_u64().unwrap();

        reconfigure(&mut plugin, json!({ "threshold_ms": 500 }));

        let updated = ask(&mut plugin, &session, &[fast_id, exact_id]);

        assert!(updated["epoch"].as_u64().unwrap() > epoch_before);
        assert_eq!(
            updated["latencies"],
            json!([[fast_id.0, 1_999], [exact_id.0, 2_000]])
        );
    }

    #[test]
    fn sent_measure_ignores_missing_non_numeric_and_implausible_nonces() {
        let session = Session::default();
        let mut plugin = configured(MessageLatency::default(), json!({ "threshold_ms": 100 }));

        let base = NOW.unix_millis;
        let missing = snowflake_at(base, 1);
        let text_nonce = snowflake_at(base, 2);
        let small_int = snowflake_at(base, 3);
        let unix_millis_nonce = snowflake_at(base, 4);
        let too_old = snowflake_at(base, 5);
        let future_nonce = snowflake_at(base, 6);
        let numeric_json = snowflake_at(base + 3_500, 7);

        let cases = [
            json!({ "id": missing.to_string() }),
            json!({ "id": text_nonce.to_string(), "nonce": "not-a-snowflake" }),
            json!({ "id": small_int.to_string(), "nonce": "12345" }),
            json!({ "id": unix_millis_nonce.to_string(), "nonce": base.to_string() }),
            json!({
                "id": too_old.to_string(),
                "nonce": snowflake_at(base - MAX_SENT_LATENCY_MS - 1, 5).to_string()
            }),
            json!({
                "id": future_nonce.to_string(),
                "nonce": snowflake_at(base + 5_000, 6).to_string()
            }),
            json!({
                "id": numeric_json.to_string(),
                "nonce": snowflake_at(base, 7).0
            }),
        ];

        for data in cases {
            send_message(&mut plugin, &session, base + 4_000, data);
        }

        let answer = ask(
            &mut plugin,
            &session,
            &[
                missing,
                text_nonce,
                small_int,
                unix_millis_nonce,
                too_old,
                future_nonce,
                numeric_json,
            ],
        );

        assert_eq!(answer["latencies"], json!([[numeric_json.0, 3_500]]));
    }

    #[test]
    fn arrived_measure_corrects_for_ahead_and_behind_local_clocks() {
        let session = Session::default();
        let base = NOW.unix_millis;

        let mut ahead = configured(
            MessageLatency::default(),
            json!({ "measure": "arrived", "threshold_ms": 2_000 }),
        );

        let first = snowflake_at(base, 1);
        let delayed = snowflake_at(base + 1_000, 2);
        let faster = snowflake_at(base + 2_000, 3);

        send_message(
            &mut ahead,
            &session,
            base + 5_050,
            json!({ "id": first.to_string() }),
        );
        send_message(
            &mut ahead,
            &session,
            base + 1_000 + 5_000 + 3_500,
            json!({ "id": delayed.to_string() }),
        );

        let before_refinement = ask(&mut ahead, &session, &[first, delayed]);

        assert_eq!(before_refinement["latencies"], json!([[delayed.0, 3_450]]));

        let epoch_before = before_refinement["epoch"].as_u64().unwrap();

        send_message(
            &mut ahead,
            &session,
            base + 2_000 + 5_010,
            json!({ "id": faster.to_string() }),
        );

        let after_refinement = ask(&mut ahead, &session, &[first, delayed, faster]);

        assert!(after_refinement["epoch"].as_u64().unwrap() > epoch_before);
        assert_eq!(after_refinement["latencies"], json!([[delayed.0, 3_490]]));

        let mut behind = configured(
            MessageLatency::default(),
            json!({ "measure": "arrived", "threshold_ms": 2_000 }),
        );

        send_message(
            &mut behind,
            &session,
            base - 5_000 + 50,
            json!({ "id": first.to_string() }),
        );
        send_message(
            &mut behind,
            &session,
            base + 1_000 - 5_000 + 2_550,
            json!({ "id": delayed.to_string() }),
        );

        assert_eq!(
            ask(&mut behind, &session, &[first, delayed])["latencies"],
            json!([[delayed.0, 2_500]])
        );
    }

    #[test]
    fn arrived_measure_excludes_loaded_history_and_resets_clock_offset_on_ready() {
        let session = Session::default();
        let base = NOW.unix_millis;
        let mut plugin = configured(
            MessageLatency::default(),
            json!({ "measure": "arrived", "threshold_ms": 2_000 }),
        );

        let history_route = head(Method::GET, "/api/v9/channels/1/messages");

        assert!(!plugin.wants_response(&history_route));

        let old_history = snowflake_at(base - 300_000, 1);
        let recent_history = snowflake_at(base - 10_000, 2);

        let mut response = RestResponse {
            status: 200,
            body: Some(json!([
                {
                    "id": recent_history.to_string(),
                    "nonce": snowflake_at(base - 14_000, 2).to_string()
                },
                { "id": old_history.to_string() },
            ])),
        };

        plugin.on_response(at(&session, base), &history_route, &mut response);

        let live_fast = snowflake_at(base, 3);
        let live_slow = snowflake_at(base + 1_000, 4);

        send_message(
            &mut plugin,
            &session,
            base + 20,
            json!({ "id": live_fast.to_string() }),
        );
        send_message(
            &mut plugin,
            &session,
            base + 1_000 + 3_020,
            json!({ "id": live_slow.to_string() }),
        );

        assert_eq!(
            ask(
                &mut plugin,
                &session,
                &[old_history, recent_history, live_fast, live_slow]
            )["latencies"],
            json!([[live_slow.0, 3_000]])
        );

        let mut ready = Dispatch::new(READY, None, json!({}));

        plugin.on_dispatch(at(&session, base + 5_000), &mut ready);

        assert_eq!(
            ask(&mut plugin, &session, &[live_slow])["latencies"],
            json!([])
        );

        let after_ready_fast = snowflake_at(base + 10_000, 5);
        let after_ready_slow = snowflake_at(base + 11_000, 6);

        send_message(
            &mut plugin,
            &session,
            base + 10_000 + 10_000,
            json!({ "id": after_ready_fast.to_string() }),
        );
        send_message(
            &mut plugin,
            &session,
            base + 11_000 + 12_500,
            json!({ "id": after_ready_slow.to_string() }),
        );

        assert_eq!(
            ask(&mut plugin, &session, &[after_ready_fast, after_ready_slow])["latencies"],
            json!([[after_ready_slow.0, 2_500]])
        );
    }

    #[test]
    fn sent_measure_can_read_nonce_from_loaded_history_without_polluting_arrived() {
        let session = Session::default();
        let base = NOW.unix_millis;
        let mut plugin = configured(
            MessageLatency::default(),
            json!({ "measure": "sent", "threshold_ms": 2_000 }),
        );

        let history_route = head(Method::GET, "/api/v9/channels/1/messages");

        assert!(plugin.wants_response(&history_route));

        let history_id = snowflake_at(base - 60_000, 1);
        let history_nonce = snowflake_at(base - 64_000, 1);

        let mut response = RestResponse {
            status: 200,
            body: Some(json!([
                { "id": history_id.to_string(), "nonce": history_nonce.to_string() },
            ])),
        };

        plugin.on_response(at(&session, base), &history_route, &mut response);

        assert_eq!(
            ask(&mut plugin, &session, &[history_id])["latencies"],
            json!([[history_id.0, 4_000]])
        );

        reconfigure(&mut plugin, json!({ "measure": "arrived" }));

        assert_eq!(
            ask(&mut plugin, &session, &[history_id])["latencies"],
            json!([])
        );
    }

    #[test]
    fn ignore_self_filters_own_messages_and_unknown_controls_are_refused() {
        let session = Session {
            user_id: Some(Snowflake(42)),
            ..Session::default()
        };
        let base = NOW.unix_millis;
        let mut plugin = configured(
            MessageLatency::default(),
            json!({ "ignore_self": true, "threshold_ms": 2_000 }),
        );

        let own = snowflake_at(base + 3_000, 1);
        let other = snowflake_at(base + 4_000, 2);

        send_message(
            &mut plugin,
            &session,
            base + 3_100,
            json!({
                "id": own.to_string(),
                "nonce": snowflake_at(base, 1).to_string(),
                "author": { "id": "42" }
            }),
        );
        send_message(
            &mut plugin,
            &session,
            base + 4_100,
            json!({
                "id": other.to_string(),
                "nonce": snowflake_at(base, 2).to_string(),
                "author": { "id": "99" }
            }),
        );

        assert_eq!(
            ask(&mut plugin, &session, &[own, other])["latencies"],
            json!([[other.0, 4_000]])
        );

        reconfigure(&mut plugin, json!({ "ignore_self": false }));

        assert_eq!(
            ask(&mut plugin, &session, &[own, other])["latencies"],
            json!([[own.0, 3_000], [other.0, 4_000]])
        );
        assert_eq!(
            plugin.on_control(at(&session, base), "other", &Value::Null),
            Err(ControlRefusal::UnknownControl)
        );
    }

    #[test]
    fn remembered_messages_are_bounded() {
        let session = Session::default();
        let base = NOW.unix_millis;
        let mut plugin = MessageLatency {
            messages: Bounded::new(2),
            ..MessageLatency::default()
        };

        let first = snowflake_at(base + 3_000, 1);
        let second = snowflake_at(base + 4_000, 2);
        let third = snowflake_at(base + 5_000, 3);

        for (index, id) in [first, second, third].into_iter().enumerate() {
            send_message(
                &mut plugin,
                &session,
                base + 6_000,
                json!({
                    "id": id.to_string(),
                    "nonce": snowflake_at(base, index as u64 + 1).to_string()
                }),
            );
        }

        assert_eq!(
            ask(&mut plugin, &session, &[first, second, third])["latencies"],
            json!([[second.0, 4_000], [third.0, 5_000]])
        );
    }
}
