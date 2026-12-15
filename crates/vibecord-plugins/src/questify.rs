use std::collections::{BTreeMap, BTreeSet};

use http::Method;
use serde_json::{Map, Value, json};

mod completion;

use vibecord_plugin_api::{
    Dispatch, DispatchFlow, Effect, Fetch, Fetched, HookContext, Notice, Plugin, PluginMeta,
    PluginSettings, RequestFlow, RequestHead, RestRequest, RestResponse, SettingKind, SettingSpec,
    Snowflake, SyntheticResponse, Timestamp,
};

use self::completion::CompletionState;
use crate::background;

const SAVED_VERSION: u64 = 2;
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
const AUTO_ENROLL: &str = "auto_enroll_quests";
const AUTO_COMPLETE: &str = "auto_complete_quests";
const AUTO_COMPLETE_COMBINATIONS: &str = "auto_complete_quest_combinations";
const COMPLETE_VIDEO_QUICKER: &str = "complete_video_quests_quicker";
const MAKE_MOBILE_VIDEO_DESKTOP: &str = "make_mobile_video_quests_desktop_compatible";
const STAGGER_SEQUENTIAL: &str = "stagger_sequential_auto_completes";
const SIMULTANEOUS_COMPLETE: &str = "auto_complete_quests_simultaneously";
const RESUME_INTERRUPTED: &str = "resume_interrupted_quests";
const HIDE_NON_AUTO_COMPLETABLE: &str = "hide_non_auto_completable_quests";
const NOTIFY_COMPLETE: &str = "notify_quest_complete";

const COMBINATION_OPTIONS: &[(&str, &str)] = &[
    ("1:WATCH_VIDEO", "Reward codes · Watch video"),
    (
        "1:WATCH_VIDEO_ON_MOBILE",
        "Reward codes · Watch video on mobile",
    ),
    (
        "1:ACHIEVEMENT_IN_ACTIVITY",
        "Reward codes · Achievement in activity",
    ),
    ("1:PLAY_ACTIVITY", "Reward codes · Play activity"),
    ("1:PLAY_ON_DESKTOP", "Reward codes · Play on desktop"),
    (
        "1:PLAY_ON_PLAYSTATION",
        "Reward codes · Play on PlayStation",
    ),
    ("1:PLAY_ON_XBOX", "Reward codes · Play on Xbox"),
    ("2:WATCH_VIDEO", "In-game items · Watch video"),
    (
        "2:WATCH_VIDEO_ON_MOBILE",
        "In-game items · Watch video on mobile",
    ),
    (
        "2:ACHIEVEMENT_IN_ACTIVITY",
        "In-game items · Achievement in activity",
    ),
    ("2:PLAY_ACTIVITY", "In-game items · Play activity"),
    ("2:PLAY_ON_DESKTOP", "In-game items · Play on desktop"),
    (
        "2:PLAY_ON_PLAYSTATION",
        "In-game items · Play on PlayStation",
    ),
    ("2:PLAY_ON_XBOX", "In-game items · Play on Xbox"),
    ("3:WATCH_VIDEO", "Collectibles · Watch video"),
    (
        "3:WATCH_VIDEO_ON_MOBILE",
        "Collectibles · Watch video on mobile",
    ),
    (
        "3:ACHIEVEMENT_IN_ACTIVITY",
        "Collectibles · Achievement in activity",
    ),
    ("3:PLAY_ACTIVITY", "Collectibles · Play activity"),
    ("3:PLAY_ON_DESKTOP", "Collectibles · Play on desktop"),
    (
        "3:PLAY_ON_PLAYSTATION",
        "Collectibles · Play on PlayStation",
    ),
    ("3:PLAY_ON_XBOX", "Collectibles · Play on Xbox"),
    ("4:WATCH_VIDEO", "Orbs · Watch video"),
    ("4:WATCH_VIDEO_ON_MOBILE", "Orbs · Watch video on mobile"),
    (
        "4:ACHIEVEMENT_IN_ACTIVITY",
        "Orbs · Achievement in activity",
    ),
    ("4:PLAY_ACTIVITY", "Orbs · Play activity"),
    ("4:PLAY_ON_DESKTOP", "Orbs · Play on desktop"),
    ("4:PLAY_ON_PLAYSTATION", "Orbs · Play on PlayStation"),
    ("4:PLAY_ON_XBOX", "Orbs · Play on Xbox"),
    ("5:WATCH_VIDEO", "Nitro codes · Watch video"),
    (
        "5:WATCH_VIDEO_ON_MOBILE",
        "Nitro codes · Watch video on mobile",
    ),
    (
        "5:ACHIEVEMENT_IN_ACTIVITY",
        "Nitro codes · Achievement in activity",
    ),
    ("5:PLAY_ACTIVITY", "Nitro codes · Play activity"),
    ("5:PLAY_ON_DESKTOP", "Nitro codes · Play on desktop"),
    ("5:PLAY_ON_PLAYSTATION", "Nitro codes · Play on PlayStation"),
    ("5:PLAY_ON_XBOX", "Nitro codes · Play on Xbox"),
];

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
    description: "Hides sponsored quest promos and the quests you do not care about (by reward, task, status or name), tells you when new quests arrive, and can enrol in and auto-complete compatible quests. Auto-completing reports quest progress that did not happen, which Discord's platform manipulation policy forbids and can restrict quests or the account. Hide Quests, when on, hides every quest first.",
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
        SettingSpec {
            key: AUTO_COMPLETE,
            description: "Auto-complete eligible quests whose reward and task combination is listed below. Reports progress that did not happen, against Discord's platform manipulation policy.",
            kind: SettingKind::Bool { default: false },
        },
        SettingSpec {
            key: AUTO_ENROLL,
            description: "Auto-enrol in eligible quests without auto-completing them.",
            kind: SettingKind::Bool { default: false },
        },
        SettingSpec {
            key: AUTO_COMPLETE_COMBINATIONS,
            description: "Quest reward and task pairs to auto-complete. All supported pairs are selected by default; turn off any you do not want.",
            kind: SettingKind::MultiChoice {
                default: "all",
                options: COMBINATION_OPTIONS,
            },
        },
        SettingSpec {
            key: COMPLETE_VIDEO_QUICKER,
            description: "Use Discord's 24-second video leeway and time elapsed since enrolment when auto-completing video quests.",
            kind: SettingKind::Bool { default: false },
        },
        SettingSpec {
            key: MAKE_MOBILE_VIDEO_DESKTOP,
            description: "Offer mobile-only video quests a desktop video task (and auto-complete them on desktop).",
            kind: SettingKind::Bool { default: false },
        },
        SettingSpec {
            key: STAGGER_SEQUENTIAL,
            description: "Wait a random 5 seconds to 3 minutes between sequentially auto-completed quests.",
            kind: SettingKind::Bool { default: true },
        },
        SettingSpec {
            key: SIMULTANEOUS_COMPLETE,
            description: "Auto-complete queued quests at the same time instead of one after another.",
            kind: SettingKind::Bool { default: false },
        },
        SettingSpec {
            key: RESUME_INTERRUPTED,
            description: "Resume interrupted auto-completions for an hour after a restart or reload.",
            kind: SettingKind::Bool { default: false },
        },
        SettingSpec {
            key: HIDE_NON_AUTO_COMPLETABLE,
            description: "Hide incomplete unclaimed quests with no enabled auto-completion reward and task combination.",
            kind: SettingKind::Bool { default: false },
        },
        SettingSpec {
            key: NOTIFY_COMPLETE,
            description: "Show a desktop notification when a quest completes.",
            kind: SettingKind::Bool { default: true },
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
    completion: CompletionState,
    dirty: bool,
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
            completion: CompletionState::default(),
            dirty: false,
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

        quests.retain(|quest| !self.listing_hides(quest, now));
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
            self.dirty = true;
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

        let (resume, rate_limits) = self.completion.save_fields();

        self.effects.push(Effect::Save(json!({
            "version": SAVED_VERSION,
            "accounts": accounts,
            "resume": resume,
            "rate_limits": rate_limits,
        })));

        self.dirty = false;
        self.completion.clear_dirty();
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
        self.configure_completion(settings);
    }

    fn restore(&mut self, saved: &Value) {
        let version = saved.get("version").and_then(Value::as_u64);

        if !matches!(version, Some(1 | 2)) {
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
        self.completion.restore_fields(saved);
        self.dirty = false;
    }

    fn take_effects(&mut self) -> Vec<Effect> {
        if self.dirty || self.completion.is_dirty() {
            self.save();
        }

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

        let raw_quests = listing
            .get("quests")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();

        if let Some(account) = context.session.user_id {
            self.observe_listing(account, listing, context.now);
            self.observe_completion_listing(account, &raw_quests, context.now);
        }

        self.filter_listing(listing, context.now);
        self.inject_mobile_video_tasks(listing);
        self.advance_completion(context.now);
    }

    fn wants_dispatch(&self, name: &str) -> bool {
        self.completion_wants_dispatch(name)
            || (self.fetch_every.is_some() && name == FETCH_TRIGGER)
    }

    fn on_dispatch(&mut self, context: HookContext<'_>, event: &mut Dispatch) -> DispatchFlow {
        self.completion_on_dispatch(context, event);

        if context.session.user_id.is_some() && self.fetch_due(context.now) {
            self.last_fetch = Some(context.now);

            background::queue(
                &mut self.effects,
                vec![Fetch::discord(Method::GET, "/quests/@me").tagged(FETCH_TAG)],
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

        if let (Some(listing), Some(account)) = (listing.as_ref(), context.session.user_id) {
            self.observe_listing(account, listing, context.now);

            let raw = listing
                .get("quests")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();

            self.observe_completion_listing(account, &raw, context.now);
        }

        self.completion_on_fetches(context, fetched);
        self.advance_completion(context.now);

        Vec::new()
    }

    fn on_timer(&mut self, context: HookContext<'_>) {
        self.completion_on_timer(context);
    }
}

#[cfg(test)]
mod tests {
    use vibecord_plugin_api::{Fetch, FetchResponse, FetchTarget, Session};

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
            fetch: Fetch::discord(Method::GET, "/quests/@me").tagged(FETCH_TAG),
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
    fn context_at(session: &Session, millis: i64) -> HookContext<'_> {
        HookContext {
            session,
            now: Timestamp::from_unix_millis(NOW.unix_millis + millis),
        }
    }

    fn with_task(mut value: Value, task: &str, target: u64) -> Value {
        value["config"]["task_config_v2"]["tasks"][task]["target"] = json!(target);

        value
    }

    fn configured_quest(id: u64, reward: u64, task: &str, target: u64) -> Value {
        with_task(quest(id, "Test Quest", reward, task), task, target)
    }

    fn fetched(fetch: Fetch, status: u16, body: Value) -> Fetched {
        let bytes = if body.is_null() {
            Vec::new()
        } else {
            body.to_string().into_bytes()
        };

        Fetched {
            fetch,
            result: Ok(FetchResponse {
                status,
                content_type: Some("application/json".into()),
                body: bytes,
            }),
        }
    }

    fn fetched_effects(plugin: &mut Questify) -> Vec<Fetch> {
        plugin
            .take_effects()
            .into_iter()
            .filter_map(|effect| match effect {
                Effect::Fetch(batch) => Some(batch),
                _ => None,
            })
            .flatten()
            .collect()
    }

    fn deliver(plugin: &mut Questify, fetch: Fetch, status: u16, body: Value) {
        deliver_at(plugin, fetch, status, body, NOW);
    }

    fn deliver_at(plugin: &mut Questify, fetch: Fetch, status: u16, body: Value, now: Timestamp) {
        let session = session();
        let context_at = HookContext {
            session: &session,
            now,
        };

        plugin.on_background_fetched(context_at, &[fetched(fetch, status, body)]);
    }

    fn discord_route(fetch: &Fetch) -> &str {
        match &fetch.target {
            FetchTarget::Discord { route } => route,
            other => panic!("expected a Discord fetch, got {other:?}"),
        }
    }

    fn web_url(fetch: &Fetch) -> &str {
        match &fetch.target {
            FetchTarget::Web { url } => url,
            other => panic!("expected a web fetch, got {other:?}"),
        }
    }

    fn effect_after(plugin: &mut Questify) -> Option<u64> {
        plugin
            .take_effects()
            .into_iter()
            .find_map(|effect| match effect {
                Effect::Timer { after_millis } => Some(after_millis),
                _ => None,
            })
    }

    #[test]
    fn auto_completes_a_video_quest_from_enrollment_to_notice() {
        let session = session();
        let mut plugin = configured(
            Questify::default(),
            json!({
                "auto_complete_quests": true,
                "auto_complete_quest_combinations": "4:WATCH_VIDEO",
                "complete_video_quests_quicker": true,
                "stagger_sequential_auto_completes": false,
            }),
        );

        respond(
            &mut plugin,
            listing(vec![configured_quest(1, ORBS, "WATCH_VIDEO", 30)]),
        );

        let fetches = fetched_effects(&mut plugin);

        assert_eq!(fetches.len(), 1);
        assert_eq!(discord_route(&fetches[0]), "/quests/1/enroll");
        assert_eq!(fetches[0].method, Method::POST);
        assert_eq!(fetches[0].body.as_ref().unwrap()["location"], json!(11));

        deliver(
            &mut plugin,
            fetches.into_iter().next().unwrap(),
            200,
            json!({ "enrolled_at": "2025-12-10T20:43:20Z" }),
        );

        let fetches = fetched_effects(&mut plugin);

        assert_eq!(fetches.len(), 1);
        assert_eq!(discord_route(&fetches[0]), "/quests/1/video-progress");
        assert_eq!(fetches[0].body.as_ref().unwrap()["timestamp"], json!(30));
        assert_eq!(fetches[0].body.as_ref().unwrap()["stack_trace"], json!(""));

        deliver(
            &mut plugin,
            fetches.into_iter().next().unwrap(),
            200,
            json!({ "completed_at": "2025-12-10T20:53:20Z", "claimed_at": null }),
        );

        assert_eq!(
            notices(&mut plugin),
            vec![Notice::new(
                "Quest Completed!",
                "The TEST Quest has completed."
            )]
        );
        assert!(fetched_effects(&mut plugin).is_empty());

        let _ = session;
    }

    #[test]
    fn auto_enrollment_alone_does_not_queue_auto_completion() {
        let mut plugin = configured(
            Questify::default(),
            json!({
                "auto_enroll_quests": true,
                "auto_complete_quests": false,
                "auto_complete_quest_combinations": "4:WATCH_VIDEO",
            }),
        );

        respond(
            &mut plugin,
            listing(vec![configured_quest(1, ORBS, "WATCH_VIDEO", 30)]),
        );

        let fetches = fetched_effects(&mut plugin);

        assert_eq!(fetches.len(), 1);
        assert_eq!(discord_route(&fetches[0]), "/quests/1/enroll");

        deliver(
            &mut plugin,
            fetches.into_iter().next().unwrap(),
            200,
            json!({ "enrolled_at": "2025-12-10T20:53:20Z" }),
        );

        assert!(fetched_effects(&mut plugin).is_empty());
    }

    #[test]
    fn only_matching_reward_and_task_combinations_are_processed() {
        for combinations in [
            "",
            "2:WATCH_VIDEO",
            "4:PLAY_ON_DESKTOP",
            "4:WATCH_VIDEO:bad",
        ] {
            let mut plugin = configured(
                Questify::default(),
                json!({
                    "auto_complete_quests": true,
                    "auto_complete_quest_combinations": combinations,
                }),
            );

            respond(
                &mut plugin,
                listing(vec![configured_quest(1, ORBS, "WATCH_VIDEO", 30)]),
            );

            assert!(fetched_effects(&mut plugin).is_empty(), "{combinations}");
        }

        let mut plugin = configured(
            Questify::default(),
            json!({
                "auto_complete_quests": true,
                "auto_complete_quest_combinations": "reward:4",
            }),
        );

        respond(
            &mut plugin,
            listing(vec![configured_quest(1, ORBS, "WATCH_VIDEO", 30)]),
        );

        assert_eq!(fetched_effects(&mut plugin).len(), 1);
    }

    #[test]
    fn a_play_quest_heartbeats_until_target_then_sends_terminal() {
        let session = session();
        let mut value = configured_quest(1, ORBS, "PLAY_ON_DESKTOP", 120);

        value["config"]["task_config_v2"]["tasks"]["PLAY_ON_DESKTOP"]["applications"] =
            json!([{ "id": "99" }]);
        value["user_status"] = json!({
            "enrolled_at": "2025-12-10T20:53:20Z",
            "progress": { "PLAY_ON_DESKTOP": { "value": 0 } },
        });

        let mut plugin = configured(
            Questify::default(),
            json!({
                "auto_complete_quests": true,
                "auto_complete_quest_combinations": "4:PLAY_ON_DESKTOP",
                "stagger_sequential_auto_completes": false,
            }),
        );

        respond(&mut plugin, listing(vec![value]));

        let fetches = fetched_effects(&mut plugin);

        assert_eq!(fetches.len(), 1);
        assert_eq!(discord_route(&fetches[0]), "/quests/1/heartbeat");
        assert_eq!(
            fetches[0].body.as_ref().unwrap()["application_id"],
            json!("99")
        );
        assert_eq!(fetches[0].body.as_ref().unwrap()["terminal"], json!(false));

        let now = Timestamp::from_unix_millis(NOW.unix_millis);

        deliver_at(
            &mut plugin,
            fetches.into_iter().next().unwrap(),
            200,
            json!({ "progress": { "PLAY_ON_DESKTOP": { "value": 65 } } }),
            now,
        );

        assert_eq!(effect_after(&mut plugin), Some(56_000));

        plugin.on_timer(context_at(&session, 56_000));

        let later = Timestamp::from_unix_millis(NOW.unix_millis + 56_000);
        let fetches = fetched_effects(&mut plugin);

        assert_eq!(fetches.len(), 1);
        assert_eq!(discord_route(&fetches[0]), "/quests/1/heartbeat");
        assert_eq!(fetches[0].body.as_ref().unwrap()["terminal"], json!(false));

        deliver_at(
            &mut plugin,
            fetches.into_iter().next().unwrap(),
            200,
            json!({ "progress": { "PLAY_ON_DESKTOP": { "value": 120 } }, "completed_at": null }),
            later,
        );

        let fetches = fetched_effects(&mut plugin);

        assert_eq!(fetches.len(), 1);
        assert_eq!(discord_route(&fetches[0]), "/quests/1/heartbeat");
        assert_eq!(fetches[0].body.as_ref().unwrap()["terminal"], json!(true));

        deliver_at(
            &mut plugin,
            fetches.into_iter().next().unwrap(),
            200,
            json!({ "progress": { "PLAY_ON_DESKTOP": { "value": 120 } }, "completed_at": "2025-12-10T20:54:16Z" }),
            later,
        );

        assert_eq!(
            notices(&mut plugin),
            vec![Notice::new(
                "Quest Completed!",
                "The TEST Quest has completed."
            )]
        );
    }

    #[test]
    fn completes_an_achievement_quest_through_discordsays_and_cleans_up_the_grant() {
        let mut value = configured_quest(1, ORBS, "ACHIEVEMENT_IN_ACTIVITY", 300);

        value["config"]["task_config_v2"]["tasks"]["ACHIEVEMENT_IN_ACTIVITY"]["applications"] =
            json!([{ "id": "99" }]);
        value["user_status"] = json!({ "enrolled_at": "2025-12-10T20:53:20Z" });

        let mut plugin = configured(
            Questify::default(),
            json!({
                "auto_complete_quests": true,
                "auto_complete_quest_combinations": "4:ACHIEVEMENT_IN_ACTIVITY",
                "stagger_sequential_auto_completes": false,
            }),
        );

        respond(&mut plugin, listing(vec![value]));

        let fetches = fetched_effects(&mut plugin);

        assert_eq!(fetches.len(), 1);
        assert_eq!(discord_route(&fetches[0]), "/oauth2/tokens");

        deliver(
            &mut plugin,
            fetches.into_iter().next().unwrap(),
            200,
            json!([]),
        );

        let fetches = fetched_effects(&mut plugin);

        assert_eq!(fetches.len(), 1);
        assert!(discord_route(&fetches[0]).starts_with("/oauth2/authorize?client_id=99"));
        assert!(discord_route(&fetches[0]).contains("scope=identify%20applications.entitlements"));
        assert_eq!(fetches[0].body.as_ref().unwrap()["authorize"], json!(true));

        deliver(
            &mut plugin,
            fetches.into_iter().next().unwrap(),
            200,
            json!({ "location": "https://discord.com/oauth2/authorized?code=abc123&state=" }),
        );

        let fetches = fetched_effects(&mut plugin);

        assert_eq!(fetches.len(), 1);
        assert_eq!(discord_route(&fetches[0]), "/applications/99/proxy-tickets");
        assert_eq!(fetches[0].body.as_ref().unwrap(), &json!({}));

        deliver(
            &mut plugin,
            fetches.into_iter().next().unwrap(),
            200,
            json!({ "ticket": "tick+et/=" }),
        );

        let fetches = fetched_effects(&mut plugin);

        assert_eq!(fetches.len(), 1);
        assert_eq!(
            web_url(&fetches[0]),
            "https://99.discordsays.com/.proxy/acf/authorize"
        );
        assert_eq!(fetches[0].body.as_ref().unwrap()["code"], json!("abc123"));
        assert!(!fetches[0].follow_redirects);
        assert!(
            fetches[0]
                .headers
                .contains(&("X-Auth-Token".into(), "".into()))
        );
        assert!(
            fetches[0]
                .headers
                .iter()
                .any(|(name, value)| name == "Referer"
                    && value == "https://99.discordsays.com/?instance_id=example-cl-instance&platform=desktop&discord_proxy_ticket=tick%2Bet%2F%3D")
        );

        deliver(
            &mut plugin,
            fetches.into_iter().next().unwrap(),
            200,
            json!({ "token": "jwt" }),
        );

        let fetches = fetched_effects(&mut plugin);

        assert_eq!(fetches.len(), 1);
        assert_eq!(
            web_url(&fetches[0]),
            "https://99.discordsays.com/.proxy/acf/quest/progress"
        );
        assert_eq!(
            fetches[0].body.as_ref().unwrap(),
            &json!({ "progress": 300, "quest_id": "1" })
        );
        assert!(
            fetches[0]
                .headers
                .contains(&("X-Auth-Token".into(), "jwt".into()))
        );

        deliver(
            &mut plugin,
            fetches.into_iter().next().unwrap(),
            200,
            json!({ "status": "ok" }),
        );

        let fetches = fetched_effects(&mut plugin);

        assert_eq!(fetches.len(), 1);
        assert_eq!(discord_route(&fetches[0]), "/oauth2/tokens");

        deliver(
            &mut plugin,
            fetches.into_iter().next().unwrap(),
            200,
            json!([{ "id": "55", "application": { "id": "99" } }]),
        );

        let fetches = fetched_effects(&mut plugin);

        assert_eq!(fetches.len(), 1);
        assert_eq!(discord_route(&fetches[0]), "/oauth2/tokens/55");
        assert_eq!(fetches[0].method, Method::DELETE);

        deliver(
            &mut plugin,
            fetches.into_iter().next().unwrap(),
            204,
            Value::Null,
        );

        assert!(fetched_effects(&mut plugin).is_empty());
    }

    #[test]
    fn an_existing_oauth_grant_is_kept_after_an_achievement_quest() {
        let mut value = configured_quest(1, ORBS, "ACHIEVEMENT_IN_ACTIVITY", 300);

        value["config"]["task_config_v2"]["tasks"]["ACHIEVEMENT_IN_ACTIVITY"]["applications"] =
            json!([{ "id": "99" }]);
        value["user_status"] = json!({ "enrolled_at": "2025-12-10T20:53:20Z" });

        let mut plugin = configured(
            Questify::default(),
            json!({
                "auto_complete_quests": true,
                "auto_complete_quest_combinations": "4:ACHIEVEMENT_IN_ACTIVITY",
                "stagger_sequential_auto_completes": false,
            }),
        );

        respond(&mut plugin, listing(vec![value]));

        let fetches = fetched_effects(&mut plugin);

        deliver(
            &mut plugin,
            fetches.into_iter().next().unwrap(),
            200,
            json!([{ "id": "55", "application": { "id": "99" } }]),
        );

        let fetches = fetched_effects(&mut plugin);

        deliver(
            &mut plugin,
            fetches.into_iter().next().unwrap(),
            200,
            json!({ "location": "https://discord.com/oauth2/authorized?code=abc123" }),
        );

        let fetches = fetched_effects(&mut plugin);

        deliver(
            &mut plugin,
            fetches.into_iter().next().unwrap(),
            200,
            json!({ "ticket": "ticket" }),
        );

        let fetches = fetched_effects(&mut plugin);

        deliver(
            &mut plugin,
            fetches.into_iter().next().unwrap(),
            200,
            json!({ "token": "jwt" }),
        );

        let fetches = fetched_effects(&mut plugin);

        deliver(
            &mut plugin,
            fetches.into_iter().next().unwrap(),
            200,
            json!({ "status": "ok" }),
        );

        assert!(fetched_effects(&mut plugin).is_empty());
    }

    #[test]
    fn a_mobile_video_quest_is_offered_a_desktop_task_when_enabled() {
        let mut value = configured_quest(1, ORBS, "WATCH_VIDEO_ON_MOBILE", 30);

        value["user_status"] = json!({ "enrolled_at": "2025-12-10T20:53:20Z" });

        let mut plugin = configured(
            Questify::default(),
            json!({
                "auto_complete_quests": false,
                "make_mobile_video_quests_desktop_compatible": true,
            }),
        );

        let body = respond(&mut plugin, listing(vec![value]));
        let tasks = &body["quests"][0]["config"]["task_config_v2"]["tasks"];

        assert_eq!(tasks["WATCH_VIDEO"]["type"], json!("WATCH_VIDEO"));
        assert_eq!(tasks["WATCH_VIDEO"]["target"], json!(30));
        assert_eq!(
            tasks["WATCH_VIDEO_ON_MOBILE"]["type"],
            json!("WATCH_VIDEO_ON_MOBILE")
        );
    }

    #[test]
    fn non_auto_completable_quests_are_hidden_when_asked() {
        let mut plugin = configured(
            Questify::default(),
            json!({
                "auto_complete_quests": true,
                "auto_complete_quest_combinations": "4:WATCH_VIDEO",
                "hide_non_auto_completable_quests": true,
            }),
        );

        let body = respond(
            &mut plugin,
            listing(vec![
                configured_quest(1, ORBS, "WATCH_VIDEO", 30),
                configured_quest(2, ORBS, "PLAY_ON_DESKTOP", 30),
                {
                    let mut started = configured_quest(3, ORBS, "PLAY_ON_DESKTOP", 30);

                    started["user_status"] = json!({
                        "progress": { "PLAY_ON_DESKTOP": { "value": 1 } },
                    });

                    started
                },
            ]),
        );

        assert_eq!(names(&body), vec!["Test Quest", "Test Quest"]);
    }

    #[test]
    fn a_completed_quest_event_notifies_once() {
        let session = session();
        let mut plugin = configured(
            Questify::default(),
            json!({ "notify_quest_complete": true }),
        );

        respond(
            &mut plugin,
            listing(vec![configured_quest(1, ORBS, "WATCH_VIDEO", 30)]),
        );
        plugin.take_effects();

        let mut event = Dispatch::new(
            "QUESTS_USER_STATUS_UPDATE",
            Some(1),
            json!({
                "quest_id": "1",
                "user_status": {
                    "quest_id": "1",
                    "completed_at": "2025-12-10T20:53:20Z",
                    "claimed_at": null,
                },
            }),
        );

        plugin.on_dispatch(context(&session), &mut event);

        assert_eq!(
            notices(&mut plugin),
            vec![Notice::new(
                "Quest Completed!",
                "The TEST Quest has completed."
            )]
        );

        let mut duplicate = event.clone();

        plugin.on_dispatch(context(&session), &mut duplicate);

        assert!(notices(&mut plugin).is_empty());
    }

    #[test]
    fn an_interrupted_video_completion_resumes_from_saved_state() {
        let mut value = configured_quest(1, ORBS, "WATCH_VIDEO", 30);

        value["user_status"] = json!({ "enrolled_at": "2025-12-10T20:43:20Z" });

        let settings = json!({
            "auto_complete_quests": true,
            "auto_complete_quest_combinations": "4:WATCH_VIDEO",
            "complete_video_quests_quicker": true,
            "resume_interrupted_quests": true,
            "stagger_sequential_auto_completes": false,
        });
        let mut plugin = configured(Questify::default(), settings.clone());

        respond(&mut plugin, listing(vec![value.clone()]));

        let effects = plugin.take_effects();
        let saved = effects
            .iter()
            .find_map(|effect| match effect {
                Effect::Save(document) => Some(document.clone()),
                _ => None,
            })
            .expect("the active completion is saved");

        assert_eq!(saved["version"], json!(2));
        assert!(
            saved["resume"][ACCOUNT.to_string()]["quest_ids"]
                .as_array()
                .unwrap()
                .contains(&json!("1"))
        );

        let mut relaunched = configured(Questify::default(), settings);

        relaunched.restore(&saved);
        respond(&mut relaunched, listing(vec![value]));

        let fetches = fetched_effects(&mut relaunched);

        assert_eq!(fetches.len(), 1);
        assert_eq!(discord_route(&fetches[0]), "/quests/1/video-progress");
    }

    #[test]
    fn a_quick_video_completion_walks_progress_to_the_target() {
        let session = session();
        let mut value = configured_quest(1, ORBS, "WATCH_VIDEO", 30);

        value["user_status"] = json!({ "enrolled_at": "2025-12-10T20:53:16Z" });

        let mut plugin = configured(
            Questify::default(),
            json!({
                "auto_complete_quests": true,
                "auto_complete_quest_combinations": "4:WATCH_VIDEO",
                "complete_video_quests_quicker": true,
                "stagger_sequential_auto_completes": false,
            }),
        );

        plugin.take_effects();

        respond(&mut plugin, listing(vec![value]));

        let mut now = NOW;
        let mut completed = false;

        for _ in 0..200 {
            let effects = plugin.take_effects();
            let mut timers = Vec::new();
            let mut fetches = Vec::new();

            for effect in effects {
                match effect {
                    Effect::Fetch(batch) => fetches.extend(batch),
                    Effect::Timer { after_millis } => timers.push(after_millis),
                    _ => {}
                }
            }

            for fetch in fetches {
                assert_eq!(discord_route(&fetch), "/quests/1/video-progress");

                let timestamp = fetch.body.as_ref().unwrap()["timestamp"].as_f64().unwrap();

                assert!(timestamp <= 30.0);

                let done = timestamp >= 30.0;

                deliver_at(
                    &mut plugin,
                    fetch,
                    200,
                    if done {
                        json!({ "completed_at": "2025-12-10T20:53:20Z", "claimed_at": null })
                    } else {
                        json!({})
                    },
                    now,
                );
                completed = done;
            }

            if completed {
                break;
            }

            let Some(after_millis) = timers.into_iter().min() else {
                continue;
            };

            now = Timestamp::from_unix_millis(now.unix_millis + after_millis as i64);
            plugin.on_timer(HookContext {
                session: &session,
                now,
            });
        }

        assert!(completed);
        assert_eq!(
            notices(&mut plugin),
            vec![Notice::new(
                "Quest Completed!",
                "The TEST Quest has completed."
            )]
        );
    }

    #[test]
    fn a_rate_limited_enrollment_waits_out_retry_after() {
        let session = session();
        let mut plugin = configured(
            Questify::default(),
            json!({
                "auto_enroll_quests": true,
                "auto_complete_quest_combinations": "",
                "stagger_sequential_auto_completes": false,
            }),
        );

        plugin.take_effects();

        respond(
            &mut plugin,
            listing(vec![configured_quest(1, ORBS, "WATCH_VIDEO", 30)]),
        );

        let fetches = fetched_effects(&mut plugin);

        assert_eq!(fetches.len(), 1);
        assert_eq!(discord_route(&fetches[0]), "/quests/1/enroll");

        deliver(
            &mut plugin,
            fetches.into_iter().next().unwrap(),
            429,
            json!({ "retry_after": 5.0, "global": false }),
        );

        assert_eq!(effect_after(&mut plugin), Some(5_000));

        plugin.on_timer(context_at(&session, 5_000));

        let fetches = fetched_effects(&mut plugin);

        assert_eq!(fetches.len(), 1);
        assert_eq!(discord_route(&fetches[0]), "/quests/1/enroll");
    }

    #[test]
    fn three_enrollment_failures_stop_the_batch() {
        let session = session();
        let mut plugin = configured(
            Questify::default(),
            json!({
                "auto_enroll_quests": true,
                "stagger_sequential_auto_completes": false,
            }),
        );

        plugin.take_effects();

        let quests = (1..=4)
            .map(|id| configured_quest(id, ORBS, "WATCH_VIDEO", 30))
            .collect();

        respond(&mut plugin, listing(quests));

        let mut now = NOW;

        for attempt in 0..3 {
            let fetches = fetched_effects(&mut plugin);

            assert_eq!(fetches.len(), 1, "attempt {attempt}");
            assert_eq!(
                discord_route(&fetches[0]),
                format!("/quests/{}/enroll", attempt + 1)
            );

            deliver_at(
                &mut plugin,
                fetches.into_iter().next().unwrap(),
                404,
                json!({ "message": "not found" }),
                now,
            );

            if attempt < 2 {
                assert_eq!(effect_after(&mut plugin), Some(1_000));

                now = Timestamp::from_unix_millis(now.unix_millis + 1_000);
                plugin.on_timer(HookContext {
                    session: &session,
                    now,
                });
            }
        }

        assert!(fetched_effects(&mut plugin).is_empty());
        assert!(effect_after(&mut plugin).is_none());
    }

    #[test]
    fn an_expired_resume_state_is_dropped() {
        let mut value = configured_quest(1, ORBS, "WATCH_VIDEO", 30);

        value["user_status"] = json!({ "enrolled_at": "2025-12-10T20:43:20Z" });

        let settings = json!({
            "auto_complete_quests": true,
            "auto_complete_quest_combinations": "4:WATCH_VIDEO",
            "complete_video_quests_quicker": true,
            "resume_interrupted_quests": true,
            "stagger_sequential_auto_completes": false,
        });
        let mut plugin = configured(Questify::default(), settings.clone());

        respond(&mut plugin, listing(vec![value.clone()]));

        let saved = plugin
            .take_effects()
            .into_iter()
            .find_map(|effect| match effect {
                Effect::Save(document) => Some(document),
                _ => None,
            })
            .unwrap();
        let mut expired = saved.clone();

        expired["resume"][ACCOUNT.to_string()]["timestamp"] =
            json!(NOW.unix_millis - 60 * 60 * 1000 - 1);

        let mut relaunched = configured(
            Questify::default(),
            json!({
                "auto_complete_quests": false,
                "resume_interrupted_quests": true,
                "stagger_sequential_auto_completes": false,
            }),
        );

        relaunched.restore(&expired);
        respond(&mut relaunched, listing(vec![value]));

        assert!(fetched_effects(&mut relaunched).is_empty());
    }
    #[test]
    fn a_version_one_saved_state_still_remembers_seen_quests() {
        let mut plugin = Questify::default();

        let mut saved = json!({ "version": 1, "accounts": {} });

        saved["accounts"][ACCOUNT.to_string()] = json!(["1"]);
        plugin.restore(&saved);

        respond(
            &mut plugin,
            listing(vec![
                configured_quest(1, ORBS, "WATCH_VIDEO", 30),
                configured_quest(2, ORBS, "WATCH_VIDEO", 30),
            ]),
        );

        assert_eq!(
            notices(&mut plugin),
            vec![Notice::new("New quest", "Test Quest: 700 Orbs")]
        );
    }

    #[test]
    fn a_mobile_video_pair_injects_the_desktop_task_and_completes_on_desktop() {
        let mut plugin = configured(
            Questify::default(),
            json!({
                "auto_complete_quests": true,
                "auto_complete_quest_combinations": "4:WATCH_VIDEO_ON_MOBILE",
                "complete_video_quests_quicker": true,
                "stagger_sequential_auto_completes": false,
            }),
        );

        plugin.take_effects();

        let body = respond(
            &mut plugin,
            listing(vec![configured_quest(1, ORBS, "WATCH_VIDEO_ON_MOBILE", 30)]),
        );
        let tasks = &body["quests"][0]["config"]["task_config_v2"]["tasks"];

        assert_eq!(tasks["WATCH_VIDEO"]["type"], json!("WATCH_VIDEO"));
        assert_eq!(
            tasks["WATCH_VIDEO_ON_MOBILE"]["type"],
            json!("WATCH_VIDEO_ON_MOBILE")
        );

        let fetches = fetched_effects(&mut plugin);

        assert_eq!(fetches.len(), 1);
        assert_eq!(discord_route(&fetches[0]), "/quests/1/enroll");
    }
    #[test]
    fn auto_complete_defaults_to_every_supported_pair() {
        let mut plugin = configured(
            Questify::default(),
            json!({
                "auto_complete_quests": true,
                "stagger_sequential_auto_completes": false,
            }),
        );

        plugin.take_effects();

        respond(
            &mut plugin,
            listing(vec![configured_quest(1, ORBS, "PLAY_ON_DESKTOP", 30)]),
        );

        let fetches = fetched_effects(&mut plugin);

        assert_eq!(fetches.len(), 1);
        assert_eq!(discord_route(&fetches[0]), "/quests/1/enroll");
    }

    #[test]
    fn a_task_prefix_in_an_old_combination_value_still_matches() {
        let mut plugin = configured(
            Questify::default(),
            json!({
                "auto_complete_quests": true,
                "auto_complete_quest_combinations": "4:WATCH",
                "stagger_sequential_auto_completes": false,
            }),
        );

        plugin.take_effects();

        respond(
            &mut plugin,
            listing(vec![configured_quest(1, ORBS, "WATCH_VIDEO", 30)]),
        );

        let fetches = fetched_effects(&mut plugin);

        assert_eq!(fetches.len(), 1);
        assert_eq!(discord_route(&fetches[0]), "/quests/1/enroll");
    }
}
