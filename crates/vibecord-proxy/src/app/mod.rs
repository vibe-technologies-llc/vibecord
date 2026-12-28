mod interaction;
mod panel;
mod search;
mod store;

use std::{
    error::Error,
    sync::atomic::{AtomicU64, Ordering},
};

use http::Method;
use serde_json::{Map, Value, json};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use tokio::sync::broadcast;
use tracing::warn;
use vibecord_plugin_api::{
    ChatCommand, ChatInvocation, ChatOption, ChatOptionKind, CommandReply, Dispatch, Editor, Fetch,
    Fetched, GatewayCommand, Invocation, MessageCommand, MessageInvocation, PluginMeta,
    RequestHead, Session, SettingValue, Snowflake, Timestamp,
};

pub use self::{
    interaction::{Interaction, Origin},
    store::{SessionOnlySettings, SettingsChange, SettingsStore, StoreError},
};
use self::{
    panel::{Action, Modal, Panel},
    search::Search,
};
use crate::{ControlError, PluginHost, PluginState};

pub const APPLICATION_ID: Snowflake = Snowflake(1_448_464_298_803_200_000);
pub const APPLICATION_NAME: &str = "vibecord";
pub const SETTINGS_COMMAND: &str = "vibecord";

const SETTINGS_COMMAND_ID: Snowflake = Snowflake(APPLICATION_ID.0 + 1);
const FIRST_MESSAGE_COMMAND_ID: u64 = APPLICATION_ID.0 + 2;
const FIRST_CHAT_COMMAND_ID: u64 = APPLICATION_ID.0 + 1_000;
const MAX_FETCH_ROUNDS: u8 = 4;
const PLUGIN_OPTION: &str = "plugin";
const MAX_OPTION_CHOICES: usize = 25;
const MAX_CONTENT: usize = 4000;
const FEED_CAPACITY: usize = 64;

const CHAT_INPUT: u64 = 1;
const MESSAGE_TARGET: u64 = 3;
const STRING_OPTION: u64 = 3;
const INTEGER_OPTION: u64 = 4;
const BOOLEAN_OPTION: u64 = 5;
const USER_OPTION: u64 = 6;
const USER_INSTALL: u64 = 1;
const ALL_CONTEXTS: [u64; 3] = [0, 1, 2];
const CHAT_INPUT_MESSAGE: u64 = 20;
const CONTEXT_MENU_MESSAGE: u64 = 23;
const EPHEMERAL: u64 = 1 << 6;
const LOADING: u64 = 1 << 7;
const APPLICATION_COMMAND_INTERACTION: u64 = 2;

const COMMAND_INDEX_ROUTE: &[&str] = &["users", "@me", "application-command-index"];
const INTERACTIONS_ROUTE: &[&str] = &["interactions"];

pub struct App {
    store: Box<dyn SettingsStore>,
    feed: broadcast::Sender<Vec<Dispatch>>,
    upstream: broadcast::Sender<GatewayCommand>,
    minted: AtomicU64,
}

impl App {
    pub fn new(store: Box<dyn SettingsStore>) -> Self {
        Self {
            store,
            feed: broadcast::channel(FEED_CAPACITY).0,
            upstream: broadcast::channel(FEED_CAPACITY).0,
            minted: AtomicU64::new(0),
        }
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Vec<Dispatch>> {
        self.feed.subscribe()
    }

    pub fn subscribe_upstream(&self) -> broadcast::Receiver<GatewayCommand> {
        self.upstream.subscribe()
    }

    pub fn send_upstream(&self, command: GatewayCommand) {
        if self.upstream.send(command).is_err() {
            warn!("no gateway connection is open to send a plugin's command to Discord");
        }
    }

    pub fn publish(&self, events: Vec<Dispatch>) {
        if !events.is_empty() && self.feed.send(events).is_err() {
            warn!("no gateway connection is open to deliver a vibecord reply to the client");
        }
    }

    pub fn is_command_index(head: &RequestHead) -> bool {
        head.matches(&Method::GET, COMMAND_INDEX_ROUTE)
    }

    pub fn is_interaction(head: &RequestHead) -> bool {
        head.matches(&Method::POST, INTERACTIONS_ROUTE)
    }

    pub fn recognise(content_type: &str, body: &[u8]) -> Option<Interaction> {
        Interaction::parse_for(APPLICATION_ID, content_type, body)
    }

    pub fn extend_index(&self, index: &mut Value, host: &PluginHost) {
        let Some(object) = index.as_object_mut() else {
            return;
        };

        let plugins = host.plugins();

        push(object, "applications", application());
        push(object, "application_commands", settings_command());

        for (id, _, command) in catalog(&plugins)
            .into_iter()
            .filter(|(_, state, _)| state.enabled && !state.faulted)
        {
            push(object, "application_commands", message_command(id, command));
        }

        for (id, _, command) in chat_catalog(&plugins)
            .into_iter()
            .filter(|(_, state, _)| state.enabled && !state.faulted)
        {
            push(object, "application_commands", chat_command(id, command));
        }
    }

    pub fn message_to_fetch(
        interaction: &Interaction,
        host: &PluginHost,
    ) -> Option<(Snowflake, Snowflake)> {
        match interaction {
            Interaction::MessageCommand {
                origin,
                name,
                target,
            } if host.wants_command_target(name, *target) => Some((origin.channel_id, *target)),

            _ => None,
        }
    }

    pub fn respond(
        &self,
        interaction: &Interaction,
        target: Option<&Value>,
        host: &PluginHost,
        now: Timestamp,
    ) -> Answer {
        let reply = Reply {
            id: self.mint(now),
            origin: interaction.origin().clone(),
            session: host.session(),
            now,
        };

        match interaction {
            Interaction::ChatCommand { name, options, .. } if name == SETTINGS_COMMAND => {
                let plugins = host.plugins();
                let chosen = options
                    .iter()
                    .find(|(option, _)| option == PLUGIN_OPTION)
                    .and_then(|(_, value)| value.as_str());

                let panel = opened(&plugins, chosen);

                Answer::now(reply.created(
                    self.mint(now),
                    CHAT_INPUT_MESSAGE,
                    name,
                    CHAT_INPUT,
                    panel,
                ))
            }

            Interaction::ChatCommand { name, options, .. } => {
                let shape = Shape {
                    message_type: CHAT_INPUT_MESSAGE,
                    command: name.clone(),
                    command_type: CHAT_INPUT,
                };
                let plugins = host.plugins();
                let found = chat_catalog(&plugins)
                    .into_iter()
                    .find(|(_, state, command)| command.name == name && state.enabled);

                match found {
                    Some((_, state, _)) => {
                        let call = Call::Chat {
                            command: name.clone(),
                            channel_id: reply.origin.channel_id,
                            guild_id: reply.origin.guild_id,
                            options: options.clone(),
                        };

                        self.run_command(reply, shape, state.meta, call, host, now)
                    }

                    None => self.answered(
                        reply,
                        shape,
                        format!(
                            "No running plugin offers `/{name}`; turn its plugin on with `/vibecord`."
                        ),
                        Vec::new(),
                        now,
                    ),
                }
            }

            Interaction::MessageCommand {
                name, target: id, ..
            } => {
                let shape = Shape {
                    message_type: CONTEXT_MENU_MESSAGE,
                    command: name.clone(),
                    command_type: MESSAGE_TARGET,
                };
                let plugins = host.plugins();
                let found = catalog(&plugins)
                    .into_iter()
                    .find(|(_, state, command)| command.name == name && state.enabled);

                match found {
                    Some((_, state, _)) => {
                        let call = Call::Message {
                            command: name.clone(),
                            message_id: *id,
                            channel_id: reply.origin.channel_id,
                            guild_id: reply.origin.guild_id,
                            message: target.cloned(),
                        };

                        self.run_command(reply, shape, state.meta, call, host, now)
                    }

                    None => self.answered(
                        reply,
                        shape,
                        format!(
                            "No running plugin offers “{name}”; turn its plugin on with `/vibecord`."
                        ),
                        Vec::new(),
                        now,
                    ),
                }
            }

            Interaction::Component {
                message_id,
                custom_id,
                values,
                ..
            } => Answer::now(match Action::parse(custom_id, values) {
                Some(Action::Edit { plugin, page }) => match host
                    .plugin(&plugin)
                    .ok()
                    .and_then(|state| panel::editor(&state, *message_id, page))
                {
                    Some(modal) => reply.modal(modal),
                    None => reply.updated(*message_id, self.act(host, Action::Open { plugin })),
                },
                Some(action) => reply.updated(*message_id, self.act(host, action)),
                None => reply.updated(*message_id, panel::overview(&host.plugins(), 0, None)),
            }),
            Interaction::ModalSubmit {
                custom_id, fields, ..
            } => Answer::now(match Action::parse(custom_id, &[]) {
                Some(Action::Save { plugin, panel }) => {
                    reply.updated(panel, self.save_fields(host, &plugin, fields))
                }

                _ => reply.created(
                    self.mint(now),
                    CHAT_INPUT_MESSAGE,
                    SETTINGS_COMMAND,
                    CHAT_INPUT,
                    panel::overview(&host.plugins(), 0, Some("That form is out of date.")),
                ),
            }),
        }
    }

    pub fn resume(&self, pending: Pending, fetched: Vec<Fetched>, host: &PluginHost) -> Answer {
        let Pending {
            plugin,
            call,
            followup,
            round,
            ..
        } = pending;

        let result = host.run_fetched(plugin.id, call.invocation(), &fetched);

        match result {
            Some(result) if result.is_deferred() && round < MAX_FETCH_ROUNDS => Answer {
                events: result.dispatches,
                pending: Some(Pending {
                    plugin,
                    call,
                    followup,
                    round: round + 1,
                    fetches: result.fetches,
                }),
            },
            Some(result) if result.is_deferred() => followup.finish(
                format!(
                    "{} asked for more than {MAX_FETCH_ROUNDS} rounds of requests and was stopped.",
                    plugin.name
                ),
                result.dispatches,
            ),
            Some(result) if result.quiet => followup.withdraw(result.dispatches),
            Some(result) => followup.finish(or_nothing(result.content), result.dispatches),
            None => followup.finish(
                format!("{} stopped before it could answer.", plugin.name),
                Vec::new(),
            ),
        }
    }

    fn run_command(
        &self,
        reply: Reply,
        shape: Shape,
        plugin: &'static PluginMeta,
        call: Call,
        host: &PluginHost,
        now: Timestamp,
    ) -> Answer {
        match call.run(host, plugin.id) {
            Some(result) if result.is_deferred() => {
                let message_id = self.mint(now);
                let (mut events, placeholder) = if result.quiet {
                    (reply.retired(self.mint(now), &shape), Placeholder::Retired)
                } else {
                    (reply.loading(message_id, &shape), Placeholder::Loading)
                };

                events.extend(result.dispatches);

                Answer {
                    events,
                    pending: Some(Pending {
                        plugin,
                        call,
                        followup: Followup {
                            reply,
                            message_id,
                            shape,
                            placeholder,
                        },
                        round: 1,
                        fetches: result.fetches,
                    }),
                }
            }

            Some(result) if result.quiet => {
                let mut events = reply.retired(self.mint(now), &shape);

                events.extend(result.dispatches);

                Answer::now(events)
            }

            Some(result) => self.answered(
                reply,
                shape,
                or_nothing(result.content),
                result.dispatches,
                now,
            ),
            None => self.answered(
                reply,
                shape,
                format!("{} is not running, so it cannot answer.", plugin.name),
                Vec::new(),
                now,
            ),
        }
    }

    fn answered(
        &self,
        reply: Reply,
        shape: Shape,
        content: String,
        dispatches: Vec<Dispatch>,
        now: Timestamp,
    ) -> Answer {
        let mut events = reply.created(
            self.mint(now),
            shape.message_type,
            &shape.command,
            shape.command_type,
            Panel {
                content: panel::clip(&content, MAX_CONTENT),
                components: Vec::new(),
            },
        );

        events.extend(dispatches);

        Answer::now(events)
    }

    fn act(&self, host: &PluginHost, action: Action) -> Panel {
        let plugins_now = || host.plugins();

        let (plugin, notice) = match action {
            Action::Page { page } => return panel::overview(&plugins_now(), page, None),

            Action::Save { .. } | Action::Edit { .. } => {
                return panel::overview(&plugins_now(), 0, None);
            }

            Action::Open { plugin } => (plugin, None),

            Action::SetEnabled { plugin, enabled } => {
                let crashed = enabled && host.plugin(&plugin).is_ok_and(|state| state.faulted);
                let notice = match self.set_enabled(host, &plugin, enabled) {
                    Ok((_, saved)) => Some(notice(
                        saved,
                        if crashed {
                            "Started again."
                        } else if enabled {
                            "Turned on. It acts on traffic from now; what the client only receives at login needs a Discord restart."
                        } else {
                            "Turned off."
                        },
                    )),
                    Err(error) => Some(describe(&error)),
                };

                (plugin, notice)
            }

            Action::Flip { plugin, key } => {
                let current = host
                    .plugin(&plugin)
                    .ok()
                    .and_then(|state| state.settings.get(&key).cloned());
                let flipped = match current {
                    Some(SettingValue::Bool(value)) => Value::Bool(!value),
                    _ => Value::Null,
                };
                let notice = self.change(host, &plugin, &key, &flipped);

                (plugin, Some(notice))
            }

            Action::Choose { plugin, key, value } => {
                let notice = self.change(host, &plugin, &key, &Value::String(value));

                (plugin, Some(notice))
            }

            Action::Pick {
                plugin,
                key,
                values,
            } => {
                let picked = Value::Array(values.into_iter().map(Value::String).collect());
                let notice = self.change(host, &plugin, &key, &picked);

                (plugin, Some(notice))
            }
        };

        let plugins = plugins_now();

        match plugins.iter().find(|state| state.meta.id == plugin) {
            Some(state) => panel::plugin(state, &plugins, notice.as_deref()),
            None => panel::overview(
                &plugins,
                0,
                Some(&format!("There is no plugin `{plugin}`.")),
            ),
        }
    }

    fn change(&self, host: &PluginHost, plugin: &str, key: &str, value: &Value) -> String {
        match self.set_value(host, plugin, key, value) {
            Ok((_, saved)) => notice(saved, "Saved."),
            Err(error) => describe(&error),
        }
    }

    fn save_fields(&self, host: &PluginHost, plugin: &str, fields: &[(String, String)]) -> Panel {
        let Ok(before) = host.plugin(plugin) else {
            return panel::overview(
                &host.plugins(),
                0,
                Some(&format!("There is no plugin `{plugin}`.")),
            );
        };

        let mut notices = Vec::new();

        for (key, raw) in fields {
            let Some(spec) = before.meta.settings.iter().find(|spec| spec.key == key) else {
                continue;
            };

            if spec.kind.editor() != Editor::Typed {
                continue;
            }

            let value = panel::typed_value(spec, raw);

            if before.settings.get(key).map(SettingValue::to_json) == Some(value.clone()) {
                continue;
            }

            let notice = self.change(host, plugin, key, &value);

            if notice != "Saved." {
                notices.push(notice);
            }
        }

        let notice = if notices.is_empty() {
            "Saved.".to_owned()
        } else {
            notices.join(" ")
        };

        let plugins = host.plugins();

        match plugins.iter().find(|state| state.meta.id == plugin) {
            Some(state) => panel::plugin(state, &plugins, Some(&notice)),
            None => panel::overview(&plugins, 0, None),
        }
    }

    pub(crate) fn set_enabled(
        &self,
        host: &PluginHost,
        plugin: &str,
        enabled: bool,
    ) -> Result<(PluginState, Result<(), StoreError>), ControlError> {
        let restarts_as_configured = enabled
            && host
                .plugin(plugin)
                .is_ok_and(|state| state.enabled && state.faulted);
        let state = host.set_enabled(plugin, enabled)?;

        if restarts_as_configured {
            return Ok((state, Ok(())));
        }

        let saved = self.save_enabled(state.meta.id, enabled);

        Ok((state, saved))
    }

    pub(crate) fn save_enabled(
        &self,
        plugin: &'static str,
        enabled: bool,
    ) -> Result<(), StoreError> {
        self.persist(SettingsChange::Enabled { plugin, enabled })
    }

    pub(crate) fn set_value(
        &self,
        host: &PluginHost,
        plugin: &str,
        key: &str,
        value: &Value,
    ) -> Result<(PluginState, Result<(), StoreError>), ControlError> {
        let (state, stored) = host.update_setting(plugin, key, value)?;

        let saved = self.persist(SettingsChange::Value {
            plugin: state.meta.id,
            key,
            value: &stored,
        });

        Ok((state, saved))
    }

    pub(crate) fn set_inject(&self, enabled: bool) -> Result<(), StoreError> {
        self.persist(SettingsChange::Inject { enabled })
    }

    pub(crate) fn set_automatic_updates(&self, enabled: bool) -> Result<(), StoreError> {
        self.persist(SettingsChange::AutomaticUpdates { enabled })
    }

    fn persist(&self, change: SettingsChange<'_>) -> Result<(), StoreError> {
        self.store.save(change).inspect_err(|error| {
            warn!(error = %describe(error.as_ref()), "saving a vibecord setting failed");
        })
    }

    fn mint(&self, now: Timestamp) -> Snowflake {
        Snowflake::minted(now, self.minted.fetch_add(1, Ordering::Relaxed))
    }
}

fn opened(plugins: &[PluginState], query: Option<&str>) -> Panel {
    let Some(query) = query.map(str::trim).filter(|query| !query.is_empty()) else {
        return panel::overview(plugins, 0, None);
    };

    match Search::of(plugins, query) {
        Search::Found(state) => panel::plugin(state, plugins, None),
        missed => panel::overview(plugins, 0, missed.notice(query).as_deref()),
    }
}

fn notice(saved: Result<(), StoreError>, success: &str) -> String {
    match saved {
        Ok(()) => success.to_owned(),
        Err(error) => format!(
            "Applied for this session, but saving it failed: {}",
            describe(error.as_ref())
        ),
    }
}

pub(crate) fn describe(error: &(dyn Error + 'static)) -> String {
    let mut text = error.to_string();
    let mut source = error.source();

    while let Some(cause) = source {
        text.push_str(": ");
        text.push_str(&cause.to_string());
        source = cause.source();
    }

    text
}

pub struct Answer {
    pub events: Vec<Dispatch>,
    pub pending: Option<Pending>,
}

impl Answer {
    fn now(events: Vec<Dispatch>) -> Self {
        Self {
            events,
            pending: None,
        }
    }
}

pub struct Pending {
    plugin: &'static PluginMeta,
    call: Call,
    followup: Followup,
    round: u8,
    fetches: Vec<Fetch>,
}

impl Pending {
    pub fn plugin(&self) -> &'static str {
        self.plugin.id
    }

    pub fn take_fetches(&mut self) -> Vec<Fetch> {
        std::mem::take(&mut self.fetches)
    }
}

enum Call {
    Message {
        command: String,
        message_id: Snowflake,
        channel_id: Snowflake,
        guild_id: Option<Snowflake>,
        message: Option<Value>,
    },
    Chat {
        command: String,
        channel_id: Snowflake,
        guild_id: Option<Snowflake>,
        options: Vec<(String, Value)>,
    },
}

impl Call {
    fn invocation(&self) -> Invocation<'_> {
        match self {
            Self::Message {
                command,
                message_id,
                channel_id,
                guild_id,
                message,
            } => Invocation::Message(MessageInvocation {
                command,
                message_id: *message_id,
                channel_id: *channel_id,
                guild_id: *guild_id,
                message: message.as_ref(),
            }),
            Self::Chat {
                command,
                channel_id,
                guild_id,
                options,
            } => Invocation::Chat(ChatInvocation {
                command,
                channel_id: *channel_id,
                guild_id: *guild_id,
                options,
            }),
        }
    }

    fn run(&self, host: &PluginHost, plugin: &str) -> Option<CommandReply> {
        match self.invocation() {
            Invocation::Message(invocation) => host.run_message_command(plugin, &invocation),
            Invocation::Chat(invocation) => host.run_chat_command(plugin, &invocation),
        }
    }
}

struct Shape {
    message_type: u64,
    command: String,
    command_type: u64,
}

struct Followup {
    reply: Reply,
    message_id: Snowflake,
    shape: Shape,
    placeholder: Placeholder,
}

#[derive(Clone, Copy)]
enum Placeholder {
    Loading,
    Retired,
}

impl Followup {
    fn finish(self, content: String, dispatches: Vec<Dispatch>) -> Answer {
        let panel = Panel {
            content: panel::clip(&content, MAX_CONTENT),
            components: Vec::new(),
        };
        let mut events = match self.placeholder {
            Placeholder::Loading => {
                vec![self.reply.edited(self.message_id, &self.shape, panel)]
            }

            Placeholder::Retired => {
                vec![self.reply.posted(self.message_id, &self.shape, panel)]
            }
        };

        events.extend(dispatches);

        Answer::now(events)
    }

    fn withdraw(self, dispatches: Vec<Dispatch>) -> Answer {
        let mut events = match self.placeholder {
            Placeholder::Loading => vec![self.reply.deleted(self.message_id)],
            Placeholder::Retired => Vec::new(),
        };

        events.extend(dispatches);

        Answer::now(events)
    }
}

fn or_nothing(content: String) -> String {
    if content.is_empty() {
        "Nothing to show for this message.".to_owned()
    } else {
        content
    }
}

struct Reply {
    id: Snowflake,
    origin: Origin,
    session: Session,
    now: Timestamp,
}

impl Reply {
    fn ack(&self, name: &str) -> Dispatch {
        Dispatch::new(
            name,
            None,
            json!({ "id": self.id.json(), "nonce": self.origin.nonce }),
        )
    }

    fn acknowledged(&self) -> Vec<Dispatch> {
        vec![
            self.ack("INTERACTION_CREATE"),
            self.ack("INTERACTION_SUCCESS"),
        ]
    }

    fn created(
        &self,
        message_id: Snowflake,
        message_type: u64,
        command: &str,
        command_type: u64,
        panel: Panel,
    ) -> Vec<Dispatch> {
        let mut events = self.acknowledged();
        let mut message = self.message(message_id, message_type, command, command_type, panel);

        message["timestamp"] = Value::String(rfc3339(self.now));
        events.push(Dispatch::new("MESSAGE_CREATE", None, message));
        events
    }

    fn updated(&self, message_id: Snowflake, panel: Panel) -> Vec<Dispatch> {
        let mut events = self.acknowledged();
        let mut message = self.message(
            message_id,
            CHAT_INPUT_MESSAGE,
            SETTINGS_COMMAND,
            CHAT_INPUT,
            panel,
        );

        message["timestamp"] = Value::String(rfc3339(message_id.created_at()));
        events.push(Dispatch::new("MESSAGE_UPDATE", None, message));
        events
    }

    fn loading(&self, message_id: Snowflake, shape: &Shape) -> Vec<Dispatch> {
        let mut events = self.acknowledged();
        let mut message = self.message(
            message_id,
            shape.message_type,
            &shape.command,
            shape.command_type,
            Panel {
                content: String::new(),
                components: Vec::new(),
            },
        );

        message["timestamp"] = Value::String(rfc3339(self.now));
        message["flags"] = json!(EPHEMERAL | LOADING);
        events.push(Dispatch::new("MESSAGE_CREATE", None, message));
        events
    }

    fn edited(&self, message_id: Snowflake, shape: &Shape, panel: Panel) -> Dispatch {
        let mut message = self.message(
            message_id,
            shape.message_type,
            &shape.command,
            shape.command_type,
            panel,
        );

        message["timestamp"] = Value::String(rfc3339(message_id.created_at()));
        Dispatch::new("MESSAGE_UPDATE", None, message)
    }

    fn posted(&self, message_id: Snowflake, shape: &Shape, panel: Panel) -> Dispatch {
        let mut message = self.message(
            message_id,
            shape.message_type,
            &shape.command,
            shape.command_type,
            panel,
        );

        message["timestamp"] = Value::String(rfc3339(message_id.created_at()));

        if let Some(fields) = message.as_object_mut() {
            fields.remove("nonce");
        }

        Dispatch::new("MESSAGE_CREATE", None, message)
    }

    fn retired(&self, message_id: Snowflake, shape: &Shape) -> Vec<Dispatch> {
        if self.origin.nonce.is_none() {
            return Vec::new();
        }

        let mut events = self.created(
            message_id,
            shape.message_type,
            &shape.command,
            shape.command_type,
            Panel {
                content: String::new(),
                components: Vec::new(),
            },
        );

        events.push(self.deleted(message_id));
        events
    }

    fn deleted(&self, message_id: Snowflake) -> Dispatch {
        Dispatch::new(
            "MESSAGE_DELETE",
            None,
            json!({
                "id": message_id.json(),
                "channel_id": self.origin.channel_id.json(),
                "guild_id": self.origin.guild_id.map(Snowflake::json),
            }),
        )
    }

    fn modal(&self, modal: Modal) -> Vec<Dispatch> {
        vec![
            self.ack("INTERACTION_CREATE"),
            Dispatch::new(
                "INTERACTION_MODAL_CREATE",
                None,
                json!({
                    "id": self.id.json(),
                    "nonce": self.origin.nonce,
                    "channel_id": self.origin.channel_id.json(),
                    "custom_id": modal.custom_id,
                    "title": modal.title,
                    "components": modal.components,
                    "application": { "id": APPLICATION_ID.json(), "name": APPLICATION_NAME, "icon": null },
                }),
            ),
        ]
    }

    fn message(
        &self,
        message_id: Snowflake,
        message_type: u64,
        command: &str,
        command_type: u64,
        panel: Panel,
    ) -> Value {
        let user = self.session.user.clone().unwrap_or_else(|| {
            json!({ "id": self.session.user_id.map(Snowflake::json), "username": "you", "discriminator": "0" })
        });
        let owner = self.session.user_id.map(Snowflake::json);

        let mut message = json!({
            "id": message_id.json(),
            "type": message_type,
            "channel_id": self.origin.channel_id.json(),
            "author": bot_user(),
            "content": panel.content,
            "components": panel.components,
            "embeds": [],
            "attachments": [],
            "mentions": [],
            "mention_roles": [],
            "mention_everyone": false,
            "pinned": false,
            "tts": false,
            "edited_timestamp": null,
            "flags": EPHEMERAL,
            "application_id": APPLICATION_ID.json(),
            "webhook_id": APPLICATION_ID.json(),
            "interaction": {
                "id": self.id.json(),
                "type": APPLICATION_COMMAND_INTERACTION,
                "name": command,
                "user": user,
            },
            "interaction_metadata": {
                "id": self.id.json(),
                "type": APPLICATION_COMMAND_INTERACTION,
                "name": command,
                "command_type": command_type,
                "user": user,
                "authorizing_integration_owners": { USER_INSTALL.to_string(): owner },
            },
        });

        if let Some(guild) = self.origin.guild_id {
            message["guild_id"] = guild.json();
        }

        if let Some(nonce) = &self.origin.nonce {
            message["nonce"] = Value::String(nonce.clone());
        }

        message
    }
}

fn rfc3339(moment: Timestamp) -> String {
    OffsetDateTime::from_unix_timestamp_nanos(i128::from(moment.unix_millis) * 1_000_000)
        .ok()
        .and_then(|moment| moment.format(&Rfc3339).ok())
        .unwrap_or_default()
}

fn bot_user() -> Value {
    json!({
        "id": APPLICATION_ID.json(),
        "username": APPLICATION_NAME,
        "global_name": APPLICATION_NAME,
        "avatar": null,
        "discriminator": "0000",
        "public_flags": 0,
        "bot": true,
    })
}

fn application() -> Value {
    json!({
        "id": APPLICATION_ID.json(),
        "name": APPLICATION_NAME,
        "description": "vibecord's settings and plugin actions, answered on this machine.",
        "icon": null,
        "bot_id": APPLICATION_ID.json(),
        "flags": "0",
        "embedded_surfaces": [],
    })
}

fn command_base(id: Snowflake, kind: u64, name: &str) -> Value {
    json!({
        "id": id.json(),
        "type": kind,
        "application_id": APPLICATION_ID.json(),
        "version": id.json(),
        "name": name,
        "dm_permission": true,
        "contexts": ALL_CONTEXTS,
        "integration_types": [USER_INSTALL],
    })
}

fn settings_command() -> Value {
    let mut command = command_base(SETTINGS_COMMAND_ID, CHAT_INPUT, SETTINGS_COMMAND);

    command["description"] = json!("Open vibecord's plugin settings");
    command["options"] = json!([{
        "type": STRING_OPTION,
        "name": PLUGIN_OPTION,
        "description": "Go straight to one plugin by its name",
        "required": false,
    }]);
    command
}

fn message_command(id: Snowflake, command: &MessageCommand) -> Value {
    command_base(id, MESSAGE_TARGET, command.name)
}

fn chat_command(id: Snowflake, command: &ChatCommand) -> Value {
    let mut entry = command_base(id, CHAT_INPUT, command.name);

    entry["description"] = json!(command.description);
    entry["options"] = command.options.iter().map(chat_option).collect();
    entry
}

fn chat_option(option: &ChatOption) -> Value {
    let kind = match option.kind {
        ChatOptionKind::Text | ChatOptionKind::Choice { .. } => STRING_OPTION,
        ChatOptionKind::Integer => INTEGER_OPTION,
        ChatOptionKind::Bool => BOOLEAN_OPTION,
        ChatOptionKind::User => USER_OPTION,
    };

    let mut entry = json!({
        "type": kind,
        "name": option.name,
        "description": option.description,
        "required": option.required,
    });

    if let ChatOptionKind::Choice { options } = option.kind {
        entry["choices"] = options
            .iter()
            .take(MAX_OPTION_CHOICES)
            .map(|choice| json!({ "name": choice, "value": choice }))
            .collect();
    }

    entry
}

fn catalog(plugins: &[PluginState]) -> Vec<(Snowflake, &PluginState, &'static MessageCommand)> {
    let mut next = FIRST_MESSAGE_COMMAND_ID;
    let mut entries = Vec::new();

    for state in plugins {
        let meta: &'static PluginMeta = state.meta;

        for command in meta.message_commands {
            entries.push((Snowflake(next), state, command));
            next += 1;
        }
    }

    entries
}

fn chat_catalog(plugins: &[PluginState]) -> Vec<(Snowflake, &PluginState, &'static ChatCommand)> {
    let mut next = FIRST_CHAT_COMMAND_ID;
    let mut entries = Vec::new();

    for state in plugins {
        let meta: &'static PluginMeta = state.meta;

        for command in meta.chat_commands {
            entries.push((Snowflake(next), state, command));
            next += 1;
        }
    }

    entries
}

fn push(object: &mut Map<String, Value>, key: &str, item: Value) {
    match object.get_mut(key) {
        Some(Value::Array(items)) => items.push(item),

        _ => {
            object.insert(key.to_owned(), Value::Array(vec![item]));
        }
    }
}

#[cfg(test)]
mod tests;
