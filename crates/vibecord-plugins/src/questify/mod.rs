mod completion;
mod consoles;
mod filters;
mod model;
mod settings;
#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, BTreeSet};

use http::Method;
use serde_json::{Map, Value, json};
use vibecord_plugin_api::{
    ChatInvocation, CommandReply, Dispatch, DispatchFlow, Effect, Fetch, Fetched, HookContext,
    Notice, Plugin, PluginMeta, PluginSettings, RequestFlow, RequestHead, RestRequest,
    RestResponse, Snowflake, SyntheticResponse, Timestamp,
};

use self::{
    completion::CompletionState,
    filters::Filters,
    model::Quest,
    settings::{FETCH_MINUTES, HIDE_PROMOS, META, NOTIFY_HIDDEN, NOTIFY_NEW},
};
use crate::background;

const SAVED_VERSION: u64 = 2;

const QUESTS_ROUTE: &str = "quests";

const MINE: [&str; 2] = [QUESTS_ROUTE, "@me"];

const CONNECTIONS: [&str; 3] = ["users", "@me", "connections"];

const DECISIONS: [&str; 2] = [QUESTS_ROUTE, "get-decisions"];

const DECISION_BATCH_SECONDS: u64 = 3600;

const FETCH_TAG: &str = "quests";

const FETCH_TRIGGER: &str = "MESSAGE_CREATE";

const MILLIS_PER_MINUTE: i64 = 60_000;

const MAX_NOTICES: usize = 5;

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
        head.matches(&Method::GET, &MINE) || head.matches(&Method::GET, &CONNECTIONS)
    }

    fn on_response(
        &mut self,
        context: HookContext<'_>,
        head: &RequestHead,
        response: &mut RestResponse,
    ) {
        if !(200..300).contains(&response.status) {
            return;
        }

        let Some(listing) = response.body.as_mut() else {
            return;
        };

        if head.matches(&Method::GET, &CONNECTIONS) {
            self.learn_consoles(listing, context.now);
            self.advance_completion(context.now);

            return;
        }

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

        self.completion.take_status_dispatches()
    }

    fn on_chat_command(
        &mut self,
        context: HookContext<'_>,
        _invocation: &ChatInvocation<'_>,
    ) -> CommandReply {
        CommandReply::text(self.status_report(context.now))
    }

    fn on_timer(&mut self, context: HookContext<'_>) {
        self.completion_on_timer(context);
    }
}
