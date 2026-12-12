use std::collections::{BTreeMap, BTreeSet};

use http::Method;
use serde_json::{Map, Value, json};
use vibecord_plugin_api::{
    Dispatch, DispatchFlow, Effect, Fetch, Fetched, HookContext, Notice, Plugin, PluginMeta,
    PluginSettings, RequestFlow, RequestHead, RestRequest, RestResponse, SettingKind, SettingSpec,
    Snowflake, SyntheticResponse, Timestamp,
};

use crate::background;

const SAVED_VERSION: u64 = 1;
const QUESTS_ROUTE: &str = "quests";
const MINE: [&str; 2] = [QUESTS_ROUTE, "@me"];
const DECISIONS: [&str; 2] = [QUESTS_ROUTE, "get-decisions"];
const DECISION_BATCH_SECONDS: u64 = 3600;
const FETCH_TAG: &str = "quests";
const FETCH_TRIGGER: &str = "MESSAGE_CREATE";
const MILLIS_PER_MINUTE: i64 = 60_000;
const MAX_NOTICES: usize = 5;

const HIDE_PROMOS: &str = "hide_promos";
const HIDE_CLAIMED: &str = "hide_claimed";
const HIDE_EXPIRED: &str = "hide_expired";
const HIDE_ORBS: &str = "hide_orbs";
const HIDE_NITRO: &str = "hide_nitro";
const HIDE_REWARD_CODES: &str = "hide_reward_codes";
const HIDE_IN_GAME: &str = "hide_in_game_items";
const HIDE_COLLECTIBLES: &str = "hide_collectibles";
const HIDE_VIDEO: &str = "hide_video_quests";
const HIDE_PLAY: &str = "hide_play_quests";
const HIDE_STREAM: &str = "hide_stream_quests";
const HIDE_ACHIEVEMENT: &str = "hide_achievement_quests";
const HIDDEN_TERMS: &str = "hidden_terms";
const NOTIFY_NEW: &str = "notify_new";
const NOTIFY_HIDDEN: &str = "notify_hidden";
const FETCH_MINUTES: &str = "fetch_minutes";

const REWARD_CODE: u64 = 1;
const IN_GAME: u64 = 2;
const COLLECTIBLE: u64 = 3;
const ORBS: u64 = 4;
const NITRO: u64 = 5;

const VIDEO_TASKS: &[&str] = &["WATCH_VIDEO", "WATCH_VIDEO_ON_MOBILE"];
const PLAY_TASKS: &[&str] = &[
    "PLAY_ON_DESKTOP",
    "PLAY_ON_DESKTOP_V2",
    "PLAY_ACTIVITY",
    "PLAY_ON_XBOX",
    "PLAY_ON_PLAYSTATION",
];
const STREAM_TASKS: &[&str] = &["STREAM_ON_DESKTOP"];
const ACHIEVEMENT_TASKS: &[&str] = &["ACHIEVEMENT_IN_GAME", "ACHIEVEMENT_IN_ACTIVITY"];

static META: PluginMeta = PluginMeta {
    id: "questify",
    name: "Questify",
    description: "Hides sponsored quest promos and the quests you do not care about (by reward, task, status or name), and tells you when new quests arrive. Hide Quests, when on, hides every quest first.",
    authors: &["vibecord", "Equicord"],
    enabled_by_default: false,
    required: false,
    settings: &[
        SettingSpec {
            key: HIDE_PROMOS,
            description: "Keep sponsored quest promos away by answering Discord's placement request with none. The Quests page still lists every quest.",
            kind: SettingKind::Bool { default: true },
        },
        SettingSpec {
            key: HIDE_CLAIMED,
            description: "Hide quests whose reward you already claimed.",
            kind: SettingKind::Bool { default: false },
        },
        SettingSpec {
            key: HIDE_EXPIRED,
            description: "Hide quests that have ended.",
            kind: SettingKind::Bool { default: false },
        },
        SettingSpec {
            key: HIDE_ORBS,
            description: "Hide quests that reward only Orbs.",
            kind: SettingKind::Bool { default: false },
        },
        SettingSpec {
            key: HIDE_NITRO,
            description: "Hide quests that reward only Nitro.",
            kind: SettingKind::Bool { default: false },
        },
        SettingSpec {
            key: HIDE_REWARD_CODES,
            description: "Hide quests that reward only redeemable codes.",
            kind: SettingKind::Bool { default: false },
        },
        SettingSpec {
            key: HIDE_IN_GAME,
            description: "Hide quests that reward only in-game items.",
            kind: SettingKind::Bool { default: false },
        },
        SettingSpec {
            key: HIDE_COLLECTIBLES,
            description: "Hide quests that reward only profile collectibles.",
            kind: SettingKind::Bool { default: false },
        },
        SettingSpec {
            key: HIDE_VIDEO,
            description: "Hide quests done by watching a video.",
            kind: SettingKind::Bool { default: false },
        },
        SettingSpec {
            key: HIDE_PLAY,
            description: "Hide quests done by playing a game or activity.",
            kind: SettingKind::Bool { default: false },
        },
        SettingSpec {
            key: HIDE_STREAM,
            description: "Hide quests done by streaming a game.",
            kind: SettingKind::Bool { default: false },
        },
        SettingSpec {
            key: HIDE_ACHIEVEMENT,
            description: "Hide quests done by reaching an achievement.",
            kind: SettingKind::Bool { default: false },
        },
        SettingSpec {
            key: HIDDEN_TERMS,
            description: "Hide quests whose name, game or publisher contains one of these comma-separated terms. Prefix a term with name:, game: or publisher: to look at that field only.",
            kind: SettingKind::Text { default: "" },
        },
        SettingSpec {
            key: NOTIFY_NEW,
            description: "Show a desktop notification when a new quest arrives.",
            kind: SettingKind::Bool { default: true },
        },
        SettingSpec {
            key: NOTIFY_HIDDEN,
            description: "Also tell about new quests the settings above hide.",
            kind: SettingKind::Bool { default: false },
        },
        SettingSpec {
            key: FETCH_MINUTES,
            description: "Look for new quests every this many minutes while messages arrive (0 looks only when Discord does).",
            kind: SettingKind::Integer {
                default: 45,
                min: 0,
                max: 1440,
            },
        },
    ],
    message_commands: &[],
    chat_commands: &[],
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TermField {
    Any,
    Name,
    Game,
    Publisher,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Term {
    field: TermField,
    value: String,
}

impl Term {
    fn parse_all(raw: &str) -> Vec<Self> {
        raw.split(',')
            .map(|entry| entry.trim().to_lowercase())
            .filter(|entry| !entry.is_empty())
            .map(|entry| Self::parse(&entry))
            .filter(|term| !term.value.is_empty())
            .collect()
    }

    fn parse(entry: &str) -> Self {
        let prefixed = entry.split_once(':').and_then(|(prefix, value)| {
            let field = match prefix.trim() {
                "name" | "quest" => TermField::Name,
                "game" | "title" => TermField::Game,
                "pub" | "publisher" => TermField::Publisher,
                _ => return None,
            };

            Some(Self {
                field,
                value: value.trim().to_owned(),
            })
        });

        prefixed.unwrap_or_else(|| Self {
            field: TermField::Any,
            value: entry.to_owned(),
        })
    }

    fn matches(&self, quest: &Quest<'_>) -> bool {
        let contains = |text: &str| text.to_lowercase().contains(&self.value);

        match self.field {
            TermField::Any => {
                contains(quest.name()) || contains(quest.game()) || contains(quest.publisher())
            }
            TermField::Name => contains(quest.name()),
            TermField::Game => contains(quest.game()),
            TermField::Publisher => contains(quest.publisher()),
        }
    }
}

#[derive(Clone, Debug, Default)]
struct Filters {
    claimed: bool,
    expired: bool,
    rewards: BTreeSet<u64>,
    tasks: BTreeSet<&'static str>,
    terms: Vec<Term>,
}

impl Filters {
    fn from_settings(settings: &PluginSettings) -> Self {
        let rewards = [
            (HIDE_ORBS, ORBS),
            (HIDE_NITRO, NITRO),
            (HIDE_REWARD_CODES, REWARD_CODE),
            (HIDE_IN_GAME, IN_GAME),
            (HIDE_COLLECTIBLES, COLLECTIBLE),
        ]
        .into_iter()
        .filter(|(key, _)| settings.bool(key))
        .map(|(_, reward)| reward)
        .collect();
        let tasks = [
            (HIDE_VIDEO, VIDEO_TASKS),
            (HIDE_PLAY, PLAY_TASKS),
            (HIDE_STREAM, STREAM_TASKS),
            (HIDE_ACHIEVEMENT, ACHIEVEMENT_TASKS),
        ]
        .into_iter()
        .filter(|(key, _)| settings.bool(key))
        .flat_map(|(_, tasks)| tasks.iter().copied())
        .collect();

        Self {
            claimed: settings.bool(HIDE_CLAIMED),
            expired: settings.bool(HIDE_EXPIRED),
            rewards,
            tasks,
            terms: Term::parse_all(settings.text(HIDDEN_TERMS)),
        }
    }

    fn hides(&self, quest: &Quest<'_>, now: Timestamp) -> bool {
        if self.claimed && quest.is_claimed() {
            return true;
        }

        if self.expired && quest.has_ended(now) {
            return true;
        }

        !quest.has_progress() && self.hides_by_relevance(quest)
    }

    fn hides_by_relevance(&self, quest: &Quest<'_>) -> bool {
        let rewards = quest.reward_types();
        let tasks = quest.task_types();

        let hidden_rewards =
            !rewards.is_empty() && rewards.iter().all(|reward| self.rewards.contains(reward));
        let hidden_tasks = !tasks.is_empty()
            && if quest.needs_every_task() {
                tasks.iter().any(|task| self.tasks.contains(task))
            } else {
                tasks.iter().all(|task| self.tasks.contains(task))
            };

        hidden_rewards || hidden_tasks || self.terms.iter().any(|term| term.matches(quest))
    }
}

struct Quest<'a>(&'a Value);

impl Quest<'_> {
    fn id(&self) -> Option<Snowflake> {
        Snowflake::field(self.0, "id")
    }

    fn text(&self, pointer: &str) -> &str {
        self.0
            .pointer(pointer)
            .and_then(Value::as_str)
            .unwrap_or_default()
    }

    fn name(&self) -> &str {
        self.text("/config/messages/quest_name")
    }

    fn game(&self) -> &str {
        self.text("/config/messages/game_title")
    }

    fn publisher(&self) -> &str {
        self.text("/config/messages/game_publisher")
    }

    fn rewards(&self) -> impl Iterator<Item = &Value> {
        self.0
            .pointer("/config/rewards_config/rewards")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
    }

    fn reward_types(&self) -> Vec<u64> {
        self.rewards()
            .filter_map(|reward| reward.get("type").and_then(Value::as_u64))
            .collect()
    }

    fn reward_names(&self) -> Vec<&str> {
        self.rewards()
            .filter_map(|reward| reward.pointer("/messages/name").and_then(Value::as_str))
            .collect()
    }

    fn task_config(&self) -> Option<&Value> {
        self.0
            .pointer("/config/task_config_v2")
            .or_else(|| self.0.pointer("/config/task_config"))
            .filter(|config| !config.is_null())
    }

    fn task_types(&self) -> Vec<&str> {
        self.task_config()
            .and_then(|config| config.get("tasks"))
            .and_then(Value::as_object)
            .into_iter()
            .flatten()
            .map(|(name, task)| task.get("type").and_then(Value::as_str).unwrap_or(name))
            .collect()
    }

    fn needs_every_task(&self) -> bool {
        self.task_config()
            .and_then(|config| config.get("join_operator"))
            .and_then(Value::as_str)
            == Some("and")
    }

    fn status(&self, key: &str) -> Option<&Value> {
        self.0
            .get("user_status")
            .and_then(|status| status.get(key))
            .filter(|value| !value.is_null())
    }

    fn is_claimed(&self) -> bool {
        self.status("claimed_at").is_some()
    }

    fn has_ended(&self, now: Timestamp) -> bool {
        Timestamp::parse_iso8601(self.text("/config/expires_at")).is_some_and(|end| end <= now)
    }

    fn has_progress(&self) -> bool {
        let finished = self.status("completed_at").is_some() || self.is_claimed();
        let streamed = self
            .status("stream_progress_seconds")
            .and_then(Value::as_f64)
            .is_some_and(|seconds| seconds > 0.0);
        let progressed = self
            .status("progress")
            .and_then(Value::as_object)
            .into_iter()
            .flatten()
            .any(|(_, task)| {
                task.get("value")
                    .and_then(Value::as_f64)
                    .is_some_and(|value| value > 0.0)
                    || task.get("completed_at").is_some_and(|at| !at.is_null())
            });

        finished || streamed || progressed
    }

    fn notice(&self) -> Notice {
        let name = [self.name(), self.game()]
            .into_iter()
            .find(|text| !text.is_empty())
            .unwrap_or("A new quest");
        let rewards = self.reward_names();

        let body = if rewards.is_empty() {
            name.to_owned()
        } else {
            format!("{name}: {}", rewards.join(", "))
        };

        Notice::new("New quest", body)
    }
}

pub struct Questify {
    hide_promos: bool,
    filters: Filters,
    notify_new: bool,
    notify_hidden: bool,
    fetch_every: Option<i64>,
    seen: BTreeMap<Snowflake, BTreeSet<Snowflake>>,
    last_fetch: Option<Timestamp>,
    effects: Vec<Effect>,
}

impl Default for Questify {
    fn default() -> Self {
        let mut plugin = Self {
            hide_promos: true,
            filters: Filters::default(),
            notify_new: true,
            notify_hidden: false,
            fetch_every: None,
            seen: BTreeMap::new(),
            last_fetch: None,
            effects: Vec::new(),
        };

        plugin.configure(&PluginSettings::defaults(META.settings));

        plugin
    }
}

impl Questify {
    fn filter_listing(&self, listing: &mut Value, now: Timestamp) {
        let Some(quests) = listing.get_mut("quests").and_then(Value::as_array_mut) else {
            return;
        };

        quests.retain(|quest| !self.filters.hides(&Quest(quest), now));
    }

    fn observe_listing(&mut self, account: Snowflake, listing: &Value, now: Timestamp) {
        let quests: Vec<&Value> = listing
            .get("quests")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .collect();
        let current: BTreeSet<Snowflake> = quests
            .iter()
            .filter_map(|quest| Quest(quest).id())
            .collect();

        if let Some(known) = self.seen.get(&account)
            && self.notify_new
        {
            let notices: Vec<Notice> = quests
                .iter()
                .map(|quest| Quest(quest))
                .filter(|quest| quest.id().is_some_and(|id| !known.contains(&id)))
                .filter(|quest| self.notify_hidden || !self.filters.hides(quest, now))
                .map(|quest| quest.notice())
                .collect();

            self.queue_notices(notices);
        }

        if self.seen.get(&account) != Some(&current) {
            self.seen.insert(account, current);
            self.save();
        }
    }

    fn queue_notices(&mut self, notices: Vec<Notice>) {
        let extra = notices.len().saturating_sub(MAX_NOTICES);

        self.effects
            .extend(notices.into_iter().take(MAX_NOTICES).map(Effect::Notify));

        if extra > 0 {
            self.effects.push(Effect::Notify(Notice::new(
                "New quests",
                format!("{extra} more new quests arrived."),
            )));
        }
    }

    fn save(&mut self) {
        let accounts: Map<String, Value> = self
            .seen
            .iter()
            .map(|(account, quests)| {
                let ids = quests
                    .iter()
                    .map(|id| Value::String(id.to_string()))
                    .collect();

                (account.to_string(), Value::Array(ids))
            })
            .collect();

        self.effects.push(Effect::Save(json!({
            "version": SAVED_VERSION,
            "accounts": accounts,
        })));
    }

    fn fetch_due(&self, now: Timestamp) -> bool {
        let Some(every) = self.fetch_every else {
            return false;
        };

        self.last_fetch
            .is_none_or(|last| now.unix_millis - last.unix_millis >= every || last > now)
    }
}

impl Plugin for Questify {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn configure(&mut self, settings: &PluginSettings) {
        let minutes = settings.integer(FETCH_MINUTES);

        self.hide_promos = settings.bool(HIDE_PROMOS);
        self.filters = Filters::from_settings(settings);
        self.notify_new = settings.bool(NOTIFY_NEW);
        self.notify_hidden = settings.bool(NOTIFY_HIDDEN);
        self.fetch_every = (minutes > 0).then(|| minutes * MILLIS_PER_MINUTE);
    }

    fn restore(&mut self, saved: &Value) {
        if saved.get("version").and_then(Value::as_u64) != Some(SAVED_VERSION) {
            return;
        }

        self.seen = saved
            .get("accounts")
            .and_then(Value::as_object)
            .into_iter()
            .flatten()
            .filter_map(|(account, ids)| {
                let quests = ids
                    .as_array()?
                    .iter()
                    .filter_map(Snowflake::from_json)
                    .collect();

                Some((account.parse().ok()?, quests))
            })
            .collect();
    }

    fn take_effects(&mut self) -> Vec<Effect> {
        std::mem::take(&mut self.effects)
    }

    fn wants_request(&self, head: &RequestHead) -> bool {
        self.hide_promos
            && (head.matches(&Method::GET, &DECISIONS) || head.matches(&Method::POST, &DECISIONS))
    }

    fn on_request(&mut self, _context: HookContext<'_>, _request: &mut RestRequest) -> RequestFlow {
        RequestFlow::Respond(SyntheticResponse::json(
            200,
            json!({ "decisions": [], "batch_ttl_seconds": DECISION_BATCH_SECONDS }),
        ))
    }

    fn wants_response(&self, head: &RequestHead) -> bool {
        head.matches(&Method::GET, &MINE)
    }

    fn on_response(
        &mut self,
        context: HookContext<'_>,
        _head: &RequestHead,
        response: &mut RestResponse,
    ) {
        if !(200..300).contains(&response.status) {
            return;
        }

        let Some(listing) = response.body.as_mut() else {
            return;
        };

        self.last_fetch = Some(context.now);

        if let Some(account) = context.session.user_id {
            self.observe_listing(account, listing, context.now);
        }

        self.filter_listing(listing, context.now);
    }

    fn wants_dispatch(&self, name: &str) -> bool {
        self.fetch_every.is_some() && name == FETCH_TRIGGER
    }

    fn on_dispatch(&mut self, context: HookContext<'_>, _event: &mut Dispatch) -> DispatchFlow {
        if context.session.user_id.is_some() && self.fetch_due(context.now) {
            self.last_fetch = Some(context.now);

            background::queue(
                &mut self.effects,
                vec![Fetch::discord(Method::GET, MINE.join("/")).tagged(FETCH_TAG)],
            );
        }

        DispatchFlow::Forward
    }

    fn on_background_fetched(
        &mut self,
        context: HookContext<'_>,
        fetched: &[Fetched],
    ) -> Vec<Dispatch> {
        let listing = Fetched::tagged(fetched, FETCH_TAG)
            .and_then(Fetched::response)
            .filter(|response| response.is_success())
            .and_then(|response| response.json());

        if let (Some(listing), Some(account)) = (listing, context.session.user_id) {
            self.observe_listing(account, &listing, context.now);
        }

        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use vibecord_plugin_api::{FetchResponse, Session};

    use super::*;
    use crate::testing::{NOW, configured, context, head};

    const ACCOUNT: u64 = 42;

    fn quest(id: u64, name: &str, reward: u64, task: &str) -> Value {
        json!({
            "id": id.to_string(),
            "config": {
                "expires_at": "2099-01-01T00:00:00+00:00",
                "messages": { "quest_name": name, "game_title": format!("{name} Game"), "game_publisher": "Publisher" },
                "rewards_config": { "rewards": [{ "type": reward, "messages": { "name": "700 Orbs" } }] },
                "task_config_v2": { "join_operator": "or", "tasks": { task: { "type": task, "target": 900 } } },
            },
            "user_status": null,
        })
    }

    fn listing(quests: Vec<Value>) -> Value {
        json!({ "quests": quests, "excluded_quests": [] })
    }

    fn session() -> Session {
        Session {
            user_id: Some(Snowflake(ACCOUNT)),
            ..Session::default()
        }
    }

    fn respond(plugin: &mut Questify, body: Value) -> Value {
        let session = session();
        let mut response = RestResponse {
            status: 200,
            body: Some(body),
        };
        let mine = head(Method::GET, "/api/v9/quests/@me");

        assert!(plugin.wants_response(&mine));

        plugin.on_response(context(&session), &mine, &mut response);

        response.body.unwrap()
    }

    fn names(body: &Value) -> Vec<&str> {
        body["quests"]
            .as_array()
            .unwrap()
            .iter()
            .map(|quest| quest["config"]["messages"]["quest_name"].as_str().unwrap())
            .collect()
    }

    fn notices(plugin: &mut Questify) -> Vec<Notice> {
        plugin
            .take_effects()
            .into_iter()
            .filter_map(|effect| match effect {
                Effect::Notify(notice) => Some(notice),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn answers_the_promo_placements_with_none() {
        let session = Session::default();
        let mut plugin = Questify::default();
        let mut request = RestRequest {
            head: head(Method::GET, "/api/v9/quests/get-decisions"),
            body: None,
        };

        assert!(plugin.wants_request(&request.head));
        assert!(!plugin.wants_request(&head(Method::GET, "/api/v9/quests/@me")));

        let RequestFlow::Respond(answer) = plugin.on_request(context(&session), &mut request)
        else {
            panic!("the placement request reached Discord");
        };

        assert_eq!(answer.body.unwrap()["decisions"], json!([]));
        assert!(
            !configured(Questify::default(), json!({ "hide_promos": false }))
                .wants_request(&request.head)
        );
    }

    #[test]
    fn hides_quests_by_reward_task_and_term() {
        let mut plugin = configured(
            Questify::default(),
            json!({ "hide_orbs": true, "hide_video_quests": true, "hidden_terms": "game:blocked, publisher:nobody" }),
        );
        let body = listing(vec![
            quest(1, "Orb Quest", ORBS, "PLAY_ON_DESKTOP"),
            quest(2, "Video Quest", COLLECTIBLE, "WATCH_VIDEO"),
            quest(3, "Blocked", COLLECTIBLE, "PLAY_ON_DESKTOP"),
            quest(4, "Kept", COLLECTIBLE, "PLAY_ON_DESKTOP"),
        ]);

        let filtered = respond(&mut plugin, body);

        assert_eq!(names(&filtered), vec!["Kept"]);
        assert_eq!(filtered["excluded_quests"], json!([]));
    }

    #[test]
    fn keeps_quests_already_in_progress_unless_claimed_ones_are_hidden() {
        let mut started = quest(1, "Started", ORBS, "WATCH_VIDEO");
        let mut claimed = quest(2, "Claimed", COLLECTIBLE, "PLAY_ON_DESKTOP");
        let mut ended = quest(3, "Ended", COLLECTIBLE, "PLAY_ON_DESKTOP");

        started["user_status"] = json!({ "progress": { "WATCH_VIDEO": { "value": 30 } } });
        claimed["user_status"] = json!({ "claimed_at": "2025-01-01T00:00:00+00:00" });
        ended["config"]["expires_at"] = json!("2020-01-01T00:00:00+00:00");

        let relevance = configured(
            Questify::default(),
            json!({ "hide_orbs": true, "hide_play_quests": true }),
        );
        let status = configured(
            Questify::default(),
            json!({ "hide_claimed": true, "hide_expired": true }),
        );
        let body = listing(vec![started, claimed, ended]);

        assert_eq!(
            names(&respond(&mut { relevance }, body.clone())),
            vec!["Started", "Claimed"]
        );
        assert_eq!(names(&respond(&mut { status }, body)), vec!["Started"]);
    }

    #[test]
    fn a_quest_needing_every_task_is_hidden_by_any_hidden_task() {
        let mut both = quest(1, "Both", COLLECTIBLE, "PLAY_ON_DESKTOP");

        both["config"]["task_config_v2"] = json!({
            "join_operator": "and",
            "tasks": { "PLAY_ON_DESKTOP": { "type": "PLAY_ON_DESKTOP" }, "WATCH_VIDEO": { "type": "WATCH_VIDEO" } },
        });

        let mut either = both.clone();

        either["id"] = json!("2");
        either["config"]["messages"]["quest_name"] = json!("Either");
        either["config"]["task_config_v2"]["join_operator"] = json!("or");

        let mut plugin = configured(Questify::default(), json!({ "hide_video_quests": true }));

        assert_eq!(
            names(&respond(&mut plugin, listing(vec![both, either]))),
            vec!["Either"]
        );
    }

    #[test]
    fn tells_about_new_quests_after_the_first_listing() {
        let mut plugin = configured(Questify::default(), json!({ "hide_orbs": true }));

        respond(
            &mut plugin,
            listing(vec![quest(1, "Old", COLLECTIBLE, "PLAY_ON_DESKTOP")]),
        );

        assert!(notices(&mut plugin).is_empty());

        respond(
            &mut plugin,
            listing(vec![
                quest(1, "Old", COLLECTIBLE, "PLAY_ON_DESKTOP"),
                quest(2, "Fresh", COLLECTIBLE, "PLAY_ON_DESKTOP"),
                quest(3, "Hidden", ORBS, "PLAY_ON_DESKTOP"),
            ]),
        );

        assert_eq!(
            notices(&mut plugin),
            vec![Notice::new("New quest", "Fresh: 700 Orbs")]
        );
    }

    #[test]
    fn remembers_seen_quests_across_launches() {
        let mut plugin = Questify::default();

        respond(
            &mut plugin,
            listing(vec![quest(1, "Old", COLLECTIBLE, "PLAY_ON_DESKTOP")]),
        );

        let saved = plugin
            .take_effects()
            .into_iter()
            .find_map(|effect| match effect {
                Effect::Save(document) => Some(document),
                _ => None,
            })
            .unwrap();
        let mut relaunched = Questify::default();

        relaunched.restore(&saved);
        respond(
            &mut relaunched,
            listing(vec![
                quest(1, "Old", COLLECTIBLE, "PLAY_ON_DESKTOP"),
                quest(2, "New", ORBS, "WATCH_VIDEO"),
            ]),
        );

        assert_eq!(
            notices(&mut relaunched),
            vec![Notice::new("New quest", "New: 700 Orbs")]
        );
    }

    #[test]
    fn looks_for_quests_in_the_background_once_per_interval() {
        let session = session();
        let mut plugin = configured(Questify::default(), json!({ "fetch_minutes": 10 }));
        let mut message = Dispatch::new(FETCH_TRIGGER, Some(1), json!({}));
        let later = |minutes: i64| HookContext {
            session: &session,
            now: Timestamp::from_unix_millis(NOW.unix_millis + minutes * MILLIS_PER_MINUTE),
        };

        assert!(plugin.wants_dispatch(FETCH_TRIGGER));

        plugin.on_dispatch(later(0), &mut message);
        plugin.on_dispatch(later(5), &mut message);

        let fetches = plugin.take_effects();

        assert!(matches!(&fetches[..], [Effect::Fetch(batch)] if batch.len() == 1));

        plugin.on_dispatch(later(10), &mut message);

        assert_eq!(plugin.take_effects().len(), 1);
        assert!(
            !configured(Questify::default(), json!({ "fetch_minutes": 0 }))
                .wants_dispatch(FETCH_TRIGGER)
        );
    }

    #[test]
    fn a_background_listing_notifies_without_rewriting_anything() {
        let session = session();
        let mut plugin = Questify::default();

        respond(&mut plugin, listing(vec![]));
        plugin.take_effects();

        let body = serde_json::to_vec(&listing(vec![quest(9, "Background", NITRO, "WATCH_VIDEO")]))
            .unwrap();
        let fetched = [Fetched {
            fetch: Fetch::discord(Method::GET, "quests/@me").tagged(FETCH_TAG),
            result: Ok(FetchResponse {
                status: 200,
                content_type: Some("application/json".into()),
                body,
            }),
        }];

        assert!(
            plugin
                .on_background_fetched(context(&session), &fetched)
                .is_empty()
        );
        assert_eq!(
            notices(&mut plugin),
            vec![Notice::new("New quest", "Background: 700 Orbs")]
        );
    }
}
