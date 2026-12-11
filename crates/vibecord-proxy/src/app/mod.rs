mod interaction;
mod panel;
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
    Dispatch, MessageCommand, MessageInvocation, PluginMeta, RequestHead, Session, SettingKind,
    SettingValue, Snowflake, Timestamp,
};

use self::panel::{Action, Modal, Panel};
pub use self::{
    interaction::{Interaction, Origin},
    store::{SessionOnlySettings, SettingsChange, SettingsStore, StoreError},
};
use crate::{ControlError, PluginHost, PluginState};

pub const APPLICATION_ID: Snowflake = Snowflake(1_448_464_298_803_200_000);
pub const APPLICATION_NAME: &str = "vibecord";
pub const SETTINGS_COMMAND: &str = "vibecord";

const SETTINGS_COMMAND_ID: Snowflake = Snowflake(APPLICATION_ID.0 + 1);
const FIRST_MESSAGE_COMMAND_ID: u64 = APPLICATION_ID.0 + 2;
const PLUGIN_OPTION: &str = "plugin";
const MAX_OPTION_CHOICES: usize = 25;
const MAX_CONTENT: usize = 4000;
const FEED_CAPACITY: usize = 64;

const CHAT_INPUT: u64 = 1;
const MESSAGE_TARGET: u64 = 3;
const STRING_OPTION: u64 = 3;
const USER_INSTALL: u64 = 1;
const ALL_CONTEXTS: [u64; 3] = [0, 1, 2];
const CHAT_INPUT_MESSAGE: u64 = 20;
const CONTEXT_MENU_MESSAGE: u64 = 23;
const EPHEMERAL: u64 = 1 << 6;
const APPLICATION_COMMAND_INTERACTION: u64 = 2;

const COMMAND_INDEX_ROUTE: &[&str] = &["users", "@me", "application-command-index"];
const INTERACTIONS_ROUTE: &[&str] = &["interactions"];

pub struct App {
    store: Box<dyn SettingsStore>,
    feed: broadcast::Sender<Vec<Dispatch>>,
    minted: AtomicU64,
}

impl App {
    pub fn new(store: Box<dyn SettingsStore>) -> Self {
        Self {
            store,
            feed: broadcast::channel(FEED_CAPACITY).0,
            minted: AtomicU64::new(0),
        }
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Vec<Dispatch>> {
        self.feed.subscribe()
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
        push(object, "application_commands", settings_command(&plugins));

        for (id, _, command) in catalog(&plugins)
            .into_iter()
            .filter(|(_, state, _)| state.enabled && !state.faulted)
        {
            push(object, "application_commands", message_command(id, command));
        }
    }

    pub fn message_target(interaction: &Interaction) -> Option<(Snowflake, Snowflake)> {
        match interaction {
            Interaction::MessageCommand { origin, target, .. } => {
                Some((origin.channel_id, *target))
            }
            _ => None,
        }
    }

    pub fn respond(
        &self,
        interaction: &Interaction,
        target: Option<&Value>,
        host: &PluginHost,
        now: Timestamp,
    ) -> Vec<Dispatch> {
        let reply = Reply {
            id: self.mint(now),
            origin: interaction.origin().clone(),
            session: host.session(),
            now,
        };

        match interaction {
            Interaction::ChatCommand { name, options, .. } => {
                let panel = if name == SETTINGS_COMMAND {
                    let plugins = host.plugins();
                    let chosen = options
                        .iter()
                        .find(|(option, _)| option == PLUGIN_OPTION)
                        .and_then(|(_, value)| value.as_str());

                    match chosen.and_then(|id| plugins.iter().find(|state| state.meta.id == id)) {
                        Some(state) => panel::plugin(state, &plugins, None),
                        None => panel::overview(&plugins, None),
                    }
                } else {
                    Panel {
                        content: format!("vibecord has no `/{name}` command."),
                        components: Vec::new(),
                    }
                };

                reply.created(self.mint(now), CHAT_INPUT_MESSAGE, name, CHAT_INPUT, panel)
            }
            Interaction::MessageCommand {
                name, target: id, ..
            } => {
                let plugins = host.plugins();
                let found = catalog(&plugins)
                    .into_iter()
                    .find(|(_, state, command)| command.name == name && state.enabled);

                let (content, dispatches) = match found {
                    Some((_, state, _)) => {
                        let invocation = MessageInvocation {
                            command: name,
                            message_id: *id,
                            channel_id: reply.origin.channel_id,
                            guild_id: reply.origin.guild_id,
                            message: target,
                        };

                        match host.run_message_command(state.meta.id, &invocation) {
                            Some(result) if result.content.is_empty() => (
                                "Nothing to show for this message.".to_owned(),
                                result.dispatches,
                            ),
                            Some(result) => (result.content, result.dispatches),
                            None => (
                                format!("{} is not running, so it cannot answer.", state.meta.name),
                                Vec::new(),
                            ),
                        }
                    }
                    None => (
                        format!(
                            "No running plugin offers “{name}”; turn its plugin on with `/vibecord`."
                        ),
                        Vec::new(),
                    ),
                };

                let mut events = reply.created(
                    self.mint(now),
                    CONTEXT_MENU_MESSAGE,
                    name,
                    MESSAGE_TARGET,
                    Panel {
                        content: panel::clip(&content, MAX_CONTENT),
                        components: Vec::new(),
                    },
                );

                events.extend(dispatches);
                events
            }
            Interaction::Component {
                message_id,
                custom_id,
                values,
                ..
            } => match Action::parse(custom_id, values) {
                Some(Action::Edit { plugin }) => match host
                    .plugin(&plugin)
                    .ok()
                    .and_then(|state| panel::editor(&state, *message_id))
                {
                    Some(modal) => reply.modal(modal),
                    None => reply.updated(*message_id, self.act(host, Action::Open { plugin })),
                },
                Some(action) => reply.updated(*message_id, self.act(host, action)),
                None => reply.updated(*message_id, panel::overview(&host.plugins(), None)),
            },
            Interaction::ModalSubmit {
                custom_id, fields, ..
            } => match Action::parse(custom_id, &[]) {
                Some(Action::Save { plugin, panel }) => {
                    reply.updated(panel, self.save_fields(host, &plugin, fields))
                }
                _ => reply.created(
                    self.mint(now),
                    CHAT_INPUT_MESSAGE,
                    SETTINGS_COMMAND,
                    CHAT_INPUT,
                    panel::overview(&host.plugins(), Some("That form is out of date.")),
                ),
            },
        }
    }

    fn act(&self, host: &PluginHost, action: Action) -> Panel {
        let plugins_now = || host.plugins();

        let (plugin, notice) = match action {
            Action::Home | Action::Save { .. } | Action::Edit { .. } => {
                return panel::overview(&plugins_now(), None);
            }
            Action::Open { plugin } => (plugin, None),
            Action::SetEnabled { plugin, enabled } => {
                let notice = match self.set_enabled(host, &plugin, enabled) {
                    Ok((_, saved)) => Some(notice(
                        saved,
                        if enabled {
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
        };

        let plugins = plugins_now();

        match plugins.iter().find(|state| state.meta.id == plugin) {
            Some(state) => panel::plugin(state, &plugins, notice.as_deref()),
            None => panel::overview(&plugins, Some(&format!("There is no plugin `{plugin}`."))),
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
                Some(&format!("There is no plugin `{plugin}`.")),
            );
        };

        let mut notices = Vec::new();

        for (key, raw) in fields {
            let Some(spec) = before.meta.settings.iter().find(|spec| spec.key == key) else {
                continue;
            };

            if matches!(
                spec.kind,
                SettingKind::Bool { .. } | SettingKind::Choice { .. }
            ) {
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
            None => panel::overview(&plugins, None),
        }
    }

    pub(crate) fn set_enabled(
        &self,
        host: &PluginHost,
        plugin: &str,
        enabled: bool,
    ) -> Result<(PluginState, Result<(), StoreError>), ControlError> {
        let state = host.set_enabled(plugin, enabled)?;
        let saved = self.persist(SettingsChange::Enabled {
            plugin: state.meta.id,
            enabled,
        });

        Ok((state, saved))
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

    fn persist(&self, change: SettingsChange<'_>) -> Result<(), StoreError> {
        self.store.save(change).inspect_err(|error| {
            warn!(error = %describe(error.as_ref()), "saving a vibecord setting failed");
        })
    }

    fn mint(&self, now: Timestamp) -> Snowflake {
        Snowflake::minted(now, self.minted.fetch_add(1, Ordering::Relaxed))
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

fn settings_command(plugins: &[PluginState]) -> Value {
    let mut command = command_base(SETTINGS_COMMAND_ID, CHAT_INPUT, SETTINGS_COMMAND);

    command["description"] = json!("Open vibecord's plugin settings");
    command["options"] = json!([{
        "type": STRING_OPTION,
        "name": PLUGIN_OPTION,
        "description": "Go straight to one plugin",
        "required": false,
        "choices": plugins.iter().take(MAX_OPTION_CHOICES).map(|state| json!({
            "name": state.meta.name,
            "value": state.meta.id,
        })).collect::<Vec<_>>(),
    }]);
    command
}

fn message_command(id: Snowflake, command: &MessageCommand) -> Value {
    command_base(id, MESSAGE_TARGET, command.name)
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
