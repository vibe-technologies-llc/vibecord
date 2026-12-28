mod upload;

use std::{
    any::Any,
    borrow::Cow,
    panic::{AssertUnwindSafe, catch_unwind},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
};

use http::HeaderMap;
use parking_lot::{Mutex, RwLock};
use serde::Deserialize;
use serde_json::{Value, json, value::RawValue};
use tokio::sync::mpsc;
use tracing::{debug, error, info, warn};
use vibecord_plugin_api::{
    ChatInvocation, CommandReply, ControlRefusal, Dispatch, DispatchFlow, Effect, Fetch, Fetched,
    GatewayCommand, HookContext, Invocation, MessageCommand, MessageInvocation, Opcode, Plugin,
    PluginMeta, PluginSettings, RequestFlow, RequestHead, RestRequest, RestResponse, SendFlow,
    Session, SettingValue, SettingsError, Snowflake, SocketEvent, SocketRequest, SyntheticResponse,
};

pub(crate) use self::upload::UploadStep;
use crate::socket::{PluginSocket, SocketConnection};

#[derive(Debug, PartialEq)]
pub enum RequestStep {
    Forward,
    Respond(SyntheticResponse),
    Fetch {
        plugin: &'static str,
        fetches: Vec<Fetch>,
    },
}

pub struct HostedPlugin {
    pub plugin: Box<dyn Plugin>,
    pub settings: PluginSettings,
    pub enabled: bool,
}

#[derive(Clone, Debug)]
pub struct PluginState {
    pub meta: &'static PluginMeta,
    pub enabled: bool,
    pub faulted: bool,
    pub fault: Option<FaultState>,
    pub settings: PluginSettings,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FaultState {
    pub hook: &'static str,
    pub message: String,
    pub can_restart: bool,
}

struct Fault {
    hook: &'static str,
    message: String,
}

const FAULT_MESSAGE_LIMIT: usize = 200;

fn panic_message(payload: &(dyn Any + Send)) -> String {
    let text = payload
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
        .unwrap_or_default();

    text.chars().take(FAULT_MESSAGE_LIMIT).collect()
}

type BuildPlugin = dyn Fn(&str) -> Option<Box<dyn Plugin>> + Send + Sync;
type SavedDocument = dyn Fn(&str) -> Option<Value> + Send + Sync;

struct Rebuilder {
    build: Box<BuildPlugin>,
    saved: Box<SavedDocument>,
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum ControlError {
    #[error("there is no plugin `{id}`")]
    UnknownPlugin { id: String },
    #[error("plugin `{id}` is always on and cannot be turned off")]
    Required { id: &'static str },
    #[error("plugin `{plugin}` refused the setting")]
    Setting {
        plugin: &'static str,
        #[source]
        source: SettingsError,
    },
    #[error("plugin `{id}` is off or stopped after a fault")]
    Off { id: &'static str },
    #[error("plugin `{id}` crashed and stays off until Discord restarts")]
    StaysOff { id: &'static str },
    #[error("plugin `{id}` stopped after a fault while taking the setting, so it was not kept")]
    FaultedOnSetting { id: &'static str },
    #[error("plugin `{plugin}` refused its in-client control `{control}`")]
    Control {
        plugin: &'static str,
        control: String,
        #[source]
        source: ControlRefusal,
    },
}

pub trait EffectSink: Send + Sync {
    fn emit(&self, plugin: &'static PluginMeta, effect: Effect);
}

pub struct NoEffects;

impl EffectSink for NoEffects {
    fn emit(&self, plugin: &'static PluginMeta, effect: Effect) {
        tracing::debug!(
            plugin = plugin.id,
            ?effect,
            "no effect sink; dropping a plugin effect"
        );
    }
}

#[derive(Debug)]
pub enum BackgroundWork {
    Fetch {
        plugin: &'static str,
        generation: u64,
        fetches: Vec<Fetch>,
    },
    Gateway {
        plugin: &'static str,
        command: GatewayCommand,
    },
    Timer {
        plugin: &'static str,
        generation: u64,
        after_millis: u64,
    },
    Socket(SocketConnection),
    Switched {
        plugin: &'static str,
    },
}

type BackgroundRoute = Arc<std::sync::OnceLock<mpsc::Sender<BackgroundWork>>>;

struct Slot {
    sink: Arc<dyn EffectSink>,
    background: BackgroundRoute,
    meta: &'static PluginMeta,
    plugin: Mutex<Box<dyn Plugin>>,
    settings: Mutex<PluginSettings>,
    enabled: AtomicBool,
    fault: Mutex<Option<Fault>>,
    generation: AtomicU64,
    socket: Mutex<PluginSocket>,
}

impl Slot {
    fn is_active(&self) -> bool {
        self.enabled.load(Ordering::Relaxed) && !self.is_faulted()
    }

    fn is_faulted(&self) -> bool {
        self.fault.lock().is_some()
    }

    fn may_restart(&self) -> bool {
        self.generation.load(Ordering::Relaxed) == FIRST_GENERATION
    }

    fn state(&self, rebuildable: bool) -> PluginState {
        let fault = self.fault.lock().as_ref().map(|fault| FaultState {
            hook: fault.hook,
            message: fault.message.clone(),
            can_restart: rebuildable && self.may_restart(),
        });

        PluginState {
            meta: self.meta,
            enabled: self.enabled.load(Ordering::Relaxed),
            faulted: fault.is_some(),
            fault,
            settings: self.settings.lock().clone(),
        }
    }

    fn to_background(&self, work: BackgroundWork) {
        let Some(route) = self.background.get() else {
            debug!(
                plugin = self.meta.id,
                "no background route; dropping a plugin's background work"
            );
            return;
        };

        if let Err(error) = route.try_send(work) {
            warn!(plugin = self.meta.id, %error, "the background queue is full or closed; dropping a plugin's background work");
        }
    }

    fn ask(
        &self,
        hook: &'static str,
        session: &Session,
        name: &str,
        input: &Value,
    ) -> Option<Result<Value, ControlRefusal>> {
        self.call(hook, None, |plugin| {
            Some(plugin.on_control(HookContext::new(session), name, input))
        })
    }

    fn call<T>(
        &self,
        hook: &'static str,
        fallback: T,
        body: impl FnOnce(&mut dyn Plugin) -> T,
    ) -> T {
        if self.is_faulted() {
            return fallback;
        }

        let mut plugin = self.plugin.lock();

        self.run(plugin.as_mut(), hook, fallback, body)
    }

    fn call_generation<T>(
        &self,
        generation: u64,
        hook: &'static str,
        fallback: T,
        body: impl FnOnce(&mut dyn Plugin) -> T,
    ) -> T {
        let mut plugin = self.plugin.lock();

        if self.generation.load(Ordering::Relaxed) != generation {
            return fallback;
        }

        self.run(plugin.as_mut(), hook, fallback, body)
    }

    fn call_connection(&self, serial: u64, event: &SocketEvent, context: HookContext<'_>) {
        let mut plugin = self.plugin.lock();

        if !self.socket.lock().accepts(serial, event) {
            return;
        }

        self.run(plugin.as_mut(), "on_socket", (), |plugin| {
            plugin.on_socket(context, event)
        });
    }

    fn socket_requested(&self, request: SocketRequest) {
        match request {
            SocketRequest::Open { port } => {
                let connection = {
                    let mut socket = self.socket.lock();

                    if !self.enabled.load(Ordering::Relaxed) {
                        socket.refuse();
                        return;
                    }

                    socket.open(self.meta.id, port)
                };

                self.to_background(BackgroundWork::Socket(connection));
            }

            SocketRequest::Send(text) => self.socket.lock().send(self.meta.id, text),
            SocketRequest::Close => self.socket.lock().close(),
        }
    }

    fn disable(&self) {
        self.enabled.store(false, Ordering::Relaxed);
        self.socket.lock().cut();
    }

    fn turn_off(&self) {
        if self.meta.required {
            warn!(
                plugin = self.meta.id,
                "a required plugin asked to turn itself off; leaving it on"
            );
            return;
        }

        self.disable();
        self.to_background(BackgroundWork::Switched {
            plugin: self.meta.id,
        });
    }

    fn run<T>(
        &self,
        plugin: &mut dyn Plugin,
        hook: &'static str,
        fallback: T,
        body: impl FnOnce(&mut dyn Plugin) -> T,
    ) -> T {
        if self.is_faulted() {
            return fallback;
        }

        let outcome = catch_unwind(AssertUnwindSafe(|| {
            let value = body(&mut *plugin);
            let effects = plugin.take_effects();

            (value, effects)
        }));

        match outcome {
            Ok((value, effects)) => {
                for effect in effects {
                    match effect {
                        Effect::Fetch(fetches) => self.to_background(BackgroundWork::Fetch {
                            plugin: self.meta.id,
                            generation: self.generation.load(Ordering::Relaxed),
                            fetches,
                        }),
                        Effect::Gateway(command) => self.to_background(BackgroundWork::Gateway {
                            plugin: self.meta.id,
                            command,
                        }),

                        Effect::Timer { after_millis } => {
                            self.to_background(BackgroundWork::Timer {
                                plugin: self.meta.id,
                                generation: self.generation.load(Ordering::Relaxed),
                                after_millis,
                            })
                        }

                        Effect::Socket(request) => self.socket_requested(request),
                        Effect::TurnOff => self.turn_off(),

                        other => self.sink.emit(self.meta, other),
                    }
                }

                value
            }

            Err(payload) => {
                self.record_fault(hook, payload.as_ref());
                fallback
            }
        }
    }

    fn record_fault(&self, hook: &'static str, payload: &(dyn Any + Send)) {
        let message = panic_message(payload);

        error!(
            plugin = self.meta.id,
            hook, message, "plugin panicked and has been disabled"
        );
        *self.fault.lock() = Some(Fault { hook, message });
        self.socket.lock().cut();
    }

    fn start_again(&self, rebuilder: &Rebuilder) -> Result<(), ControlError> {
        let stays_off = ControlError::StaysOff { id: self.meta.id };

        let mut plugin = self.plugin.lock();

        if !self.is_faulted() {
            return Ok(());
        }

        if !self.may_restart() {
            return Err(stays_off);
        }

        let fresh = match catch_unwind(AssertUnwindSafe(|| (rebuilder.build)(self.meta.id))) {
            Ok(Some(fresh)) => fresh,
            Ok(None) => return Err(stays_off),

            Err(payload) => {
                self.generation.fetch_add(1, Ordering::Relaxed);
                self.record_fault("new", payload.as_ref());

                return Err(stays_off);
            }
        };

        let old = std::mem::replace(&mut *plugin, fresh);

        if catch_unwind(AssertUnwindSafe(move || drop(old))).is_err() {
            warn!(
                plugin = self.meta.id,
                "dropping the crashed plugin panicked"
            );
        }

        self.generation.fetch_add(1, Ordering::Relaxed);
        *self.fault.lock() = None;
        self.socket.lock().forget_cut();

        let settings = self.settings.lock().clone();

        self.run(plugin.as_mut(), "configure", (), |plugin| {
            plugin.configure(&settings)
        });

        if let Some(saved) = (rebuilder.saved)(self.meta.id) {
            self.run(plugin.as_mut(), "restore", (), |plugin| {
                plugin.restore(&saved)
            });
        }

        if self.is_faulted() {
            return Err(stays_off);
        }

        info!(plugin = self.meta.id, "started a crashed plugin again");

        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Inbound {
    Unchanged,
    Rewritten(Vec<String>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outbound {
    Unchanged,
    Rewritten(String),
    Drop,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CommandOrigin {
    Client,
    Plugin,
}

#[derive(Deserialize)]
struct Envelope<'a> {
    op: u8,
    #[serde(borrow, default)]
    t: Option<Cow<'a, str>>,
    #[serde(default)]
    s: Option<u64>,
    #[serde(borrow, default)]
    d: Option<&'a RawValue>,
}

const NO_SEQUENCE: u64 = 0;
const FIRST_GENERATION: u64 = 0;

pub struct PluginHost {
    slots: Vec<Slot>,
    background: BackgroundRoute,
    files: std::sync::OnceLock<PathBuf>,
    rebuilder: std::sync::OnceLock<Rebuilder>,
    session: RwLock<Session>,
    last_sequence: AtomicU64,
}

impl PluginHost {
    pub fn new(plugins: Vec<HostedPlugin>) -> Self {
        Self::with_effects(plugins, Arc::new(NoEffects))
    }

    pub fn with_effects(plugins: Vec<HostedPlugin>, sink: Arc<dyn EffectSink>) -> Self {
        let background = BackgroundRoute::default();
        let slots = plugins
            .into_iter()
            .map(
                |HostedPlugin {
                     plugin,
                     settings,
                     enabled,
                 }| {
                    let slot = Slot {
                        sink: Arc::clone(&sink),
                        background: Arc::clone(&background),
                        meta: plugin.meta(),
                        plugin: Mutex::new(plugin),
                        settings: Mutex::new(settings.clone()),
                        enabled: AtomicBool::new(enabled),
                        fault: Mutex::new(None),
                        generation: AtomicU64::new(FIRST_GENERATION),
                        socket: Mutex::new(PluginSocket::default()),
                    };

                    slot.call("configure", (), |plugin| plugin.configure(&settings));
                    slot
                },
            )
            .collect();

        Self {
            slots,
            background,
            files: std::sync::OnceLock::new(),
            rebuilder: std::sync::OnceLock::new(),
            session: RwLock::new(Session::default()),
            last_sequence: AtomicU64::new(NO_SEQUENCE),
        }
    }

    pub fn enabled(&self) -> impl Iterator<Item = &'static PluginMeta> + '_ {
        self.slots
            .iter()
            .filter(|slot| slot.is_active())
            .map(|slot| slot.meta)
    }

    pub fn session(&self) -> Session {
        self.session.read().clone()
    }

    pub fn last_sequence(&self) -> Option<u64> {
        Some(self.last_sequence.load(Ordering::Relaxed)).filter(|seq| *seq != NO_SEQUENCE)
    }

    pub fn plugins(&self) -> Vec<PluginState> {
        self.slots.iter().map(|slot| self.state_of(slot)).collect()
    }

    pub fn plugin(&self, id: &str) -> Result<PluginState, ControlError> {
        self.slot(id).map(|slot| self.state_of(slot))
    }

    fn state_of(&self, slot: &Slot) -> PluginState {
        slot.state(self.rebuilder.get().is_some())
    }

    pub fn set_rebuilder(
        &self,
        build: impl Fn(&str) -> Option<Box<dyn Plugin>> + Send + Sync + 'static,
        saved: impl Fn(&str) -> Option<Value> + Send + Sync + 'static,
    ) -> bool {
        self.rebuilder
            .set(Rebuilder {
                build: Box::new(build),
                saved: Box::new(saved),
            })
            .is_ok()
    }

    fn active(&self, id: &str) -> Option<&Slot> {
        self.slot(id).ok().filter(|slot| slot.is_active())
    }

    fn slot(&self, id: &str) -> Result<&Slot, ControlError> {
        self.slots
            .iter()
            .find(|slot| slot.meta.id == id)
            .ok_or_else(|| ControlError::UnknownPlugin { id: id.to_owned() })
    }

    pub fn restore(&self, id: &str, saved: &Value) -> Result<(), ControlError> {
        let slot = self.slot(id)?;

        slot.call("restore", (), |plugin| plugin.restore(saved));

        Ok(())
    }

    pub fn set_enabled(&self, id: &str, enabled: bool) -> Result<PluginState, ControlError> {
        let slot = self.slot(id)?;

        if slot.meta.required && !enabled {
            return Err(ControlError::Required { id: slot.meta.id });
        }

        if enabled && slot.is_faulted() {
            let Some(rebuilder) = self.rebuilder.get() else {
                return Err(ControlError::StaysOff { id: slot.meta.id });
            };

            slot.start_again(rebuilder)?;
        }

        if enabled {
            slot.enabled.store(true, Ordering::Relaxed);
            self.tell_cut_socket(slot);
        } else {
            slot.disable();
        }

        Ok(self.state_of(slot))
    }

    fn tell_cut_socket(&self, slot: &Slot) {
        if !slot.socket.lock().take_cut() {
            return;
        }

        let session = self.session();
        let context = HookContext::new(&session);

        slot.call("on_socket", (), |plugin| {
            plugin.on_socket(context, &SocketEvent::Closed)
        });
    }

    pub fn update_setting(
        &self,
        id: &str,
        key: &str,
        value: &Value,
    ) -> Result<(PluginState, SettingValue), ControlError> {
        let slot = self.slot(id)?;
        let was_faulted = slot.is_faulted();

        let (previous, settings, stored) = {
            let mut settings = slot.settings.lock();

            let previous = settings.clone();

            let stored = settings
                .update(key, value)
                .map_err(|source| ControlError::Setting {
                    plugin: slot.meta.id,
                    source,
                })?;

            (previous, settings.clone(), stored)
        };

        slot.call("configure", (), |plugin| plugin.configure(&settings));

        if !was_faulted && slot.is_faulted() {
            *slot.settings.lock() = previous;

            return Err(ControlError::FaultedOnSetting { id: slot.meta.id });
        }

        Ok((self.state_of(slot), stored))
    }

    pub fn message_commands(&self) -> Vec<(&'static PluginMeta, &'static MessageCommand)> {
        self.slots
            .iter()
            .filter(|slot| slot.is_active())
            .flat_map(|slot| {
                slot.meta
                    .message_commands
                    .iter()
                    .map(move |command| (slot.meta, command))
            })
            .collect()
    }

    pub fn menu_entries(&self, message: Snowflake) -> Vec<(&'static str, MessageCommand)> {
        self.slots
            .iter()
            .filter(|slot| slot.is_active())
            .flat_map(|slot| {
                let offered = slot.call("menu_commands", Vec::new(), |plugin| {
                    plugin.menu_commands(message)
                });

                offered
                    .into_iter()
                    .filter_map(|command| {
                        slot.meta
                            .message_commands
                            .iter()
                            .find(|declared| declared.name == command)
                    })
                    .map(|declared| (slot.meta.id, *declared))
                    .collect::<Vec<_>>()
            })
            .collect()
    }

    pub fn wants_command_target(&self, command: &str, message: Snowflake) -> bool {
        self.slots
            .iter()
            .filter(|slot| slot.is_active())
            .find(|slot| {
                slot.meta
                    .message_commands
                    .iter()
                    .any(|declared| declared.name == command)
            })
            .is_some_and(|slot| {
                slot.call("wants_command_target", true, |plugin| {
                    plugin.wants_command_target(command, message)
                })
            })
    }

    pub fn run_message_command(
        &self,
        plugin: &str,
        invocation: &MessageInvocation<'_>,
    ) -> Option<CommandReply> {
        let slot = self.active(plugin)?;
        let session = self.session();
        let context = HookContext::new(&session);

        let reply = slot.call("on_message_command", None, |plugin| {
            Some(plugin.on_message_command(context, invocation))
        });

        self.passed_on(plugin, reply)
    }

    pub fn run_chat_command(
        &self,
        plugin: &str,
        invocation: &ChatInvocation<'_>,
    ) -> Option<CommandReply> {
        let slot = self.active(plugin)?;
        let session = self.session();
        let context = HookContext::new(&session);

        let reply = slot.call("on_chat_command", None, |plugin| {
            Some(plugin.on_chat_command(context, invocation))
        });

        self.passed_on(plugin, reply)
    }

    pub fn set_file_store(&self, root: PathBuf) -> bool {
        self.files.set(root).is_ok()
    }

    pub fn file_store(&self) -> Option<&Path> {
        self.files.get().map(PathBuf::as_path)
    }

    pub fn route_background_work(&self, route: mpsc::Sender<BackgroundWork>) -> bool {
        self.background.set(route).is_ok()
    }

    pub fn timer_fired(&self, plugin: &str, generation: u64) {
        let Some(slot) = self.active(plugin) else {
            return;
        };
        let session = self.session();
        let context = HookContext::new(&session);

        slot.call_generation(generation, "on_timer", (), |plugin| {
            plugin.on_timer(context)
        });
    }

    pub(crate) fn socket_event(&self, plugin: &str, serial: u64, event: &SocketEvent) {
        let Some(slot) = self.active(plugin) else {
            return;
        };
        let session = self.session();

        slot.call_connection(serial, event, HookContext::new(&session));
    }

    pub fn background_fetched(
        &self,
        plugin: &str,
        generation: u64,
        fetched: &[Fetched],
    ) -> Vec<Dispatch> {
        let Some(slot) = self.active(plugin) else {
            return Vec::new();
        };
        let session = self.session();
        let context = HookContext::new(&session);

        let dispatches =
            slot.call_generation(generation, "on_background_fetched", Vec::new(), |plugin| {
                plugin.on_background_fetched(context, fetched)
            });

        self.pass_after(plugin, dispatches)
    }

    pub fn run_fetched(
        &self,
        plugin: &str,
        invocation: Invocation<'_>,
        fetched: &[Fetched],
    ) -> Option<CommandReply> {
        let slot = self.active(plugin)?;
        let session = self.session();
        let context = HookContext::new(&session);

        let reply = slot.call("on_fetched", None, |plugin| {
            Some(plugin.on_fetched(context, invocation, fetched))
        });

        self.passed_on(plugin, reply)
    }

    fn wanting<'a>(
        &'a self,
        hook: &'static str,
        wants: impl Fn(&dyn Plugin) -> bool + 'a,
    ) -> impl Iterator<Item = &'a Slot> + 'a {
        self.slots
            .iter()
            .filter(move |slot| slot.is_active() && slot.call(hook, false, |plugin| wants(plugin)))
    }

    fn chain<'a>(
        slots: impl Iterator<Item = &'a Slot>,
        mut events: Vec<Dispatch>,
        context: HookContext<'_>,
    ) -> Vec<Dispatch> {
        for slot in slots {
            let mut next = Vec::with_capacity(events.len());

            for mut event in events {
                if !slot.call("wants_dispatch", false, |plugin| {
                    plugin.wants_dispatch(&event.name)
                }) {
                    next.push(event);
                    continue;
                }

                match slot.call("on_dispatch", DispatchFlow::Forward, |plugin| {
                    plugin.on_dispatch(context, &mut event)
                }) {
                    DispatchFlow::Forward => next.push(event),
                    DispatchFlow::Drop => {}
                    DispatchFlow::Replace(replacements) => next.extend(replacements),
                }
            }

            events = next;
        }

        events
    }

    pub fn pass_on(&self, producer: &str, events: Vec<Dispatch>) -> Vec<Dispatch> {
        if events.is_empty() {
            return events;
        }

        let session = self.session.read();
        let others = self
            .slots
            .iter()
            .filter(|slot| slot.meta.id != producer && slot.is_active());

        Self::chain(others, events, HookContext::new(&session))
    }

    pub fn pass_after(&self, producer: &str, events: Vec<Dispatch>) -> Vec<Dispatch> {
        if events.is_empty() {
            return events;
        }

        let session = self.session.read();
        let later = self
            .slots
            .iter()
            .skip_while(|slot| slot.meta.id != producer)
            .skip(1)
            .filter(|slot| slot.is_active());

        Self::chain(later, events, HookContext::new(&session))
    }

    fn passed_on(&self, producer: &str, reply: Option<CommandReply>) -> Option<CommandReply> {
        reply.map(|mut reply| {
            reply.dispatches = self.pass_on(producer, std::mem::take(&mut reply.dispatches));
            reply
                .dispatches
                .extend(self.redrawn(std::mem::take(&mut reply.redraws)));
            reply
        })
    }

    fn redrawn(&self, originals: Vec<Dispatch>) -> Vec<Dispatch> {
        if originals.is_empty() {
            return originals;
        }

        let session = self.session();
        let active = self.slots.iter().filter(|slot| slot.is_active());

        Self::chain(active, originals, HookContext::new(&session))
    }

    pub fn inbound(&self, text: &str) -> Inbound {
        let Ok(envelope) = serde_json::from_str::<Envelope<'_>>(text) else {
            return Inbound::Unchanged;
        };

        if let Some(seq) = envelope.s {
            self.last_sequence.fetch_max(seq, Ordering::Relaxed);
        }

        let (Opcode::DISPATCH, Some(name)) = (Opcode(envelope.op), envelope.t) else {
            return Inbound::Unchanged;
        };

        let observed = Session::observes(&name);
        let interested: Vec<&Slot> = self
            .slots
            .iter()
            .filter(|slot| {
                slot.is_active()
                    && slot.call("wants_dispatch", false, |plugin| {
                        plugin.wants_dispatch(&name)
                    })
            })
            .collect();

        if !observed && interested.is_empty() {
            return Inbound::Unchanged;
        }

        let data = match envelope
            .d
            .map(|raw| serde_json::from_str::<Value>(raw.get()))
            .transpose()
        {
            Ok(data) => data.unwrap_or(Value::Null),

            Err(error) => {
                warn!(event = %name, %error, "dispatch payload is not valid JSON; forwarding untouched");
                return Inbound::Unchanged;
            }
        };

        let event = Dispatch::new(name.into_owned(), envelope.s, data);

        if observed {
            self.session.write().observe(&event);
        }

        if interested.is_empty() {
            return Inbound::Unchanged;
        }

        let session = self.session.read();
        let events = Self::chain(
            interested.into_iter(),
            vec![event],
            HookContext::new(&session),
        );

        Inbound::Rewritten(
            events
                .into_iter()
                .map(|event| json!({ "op": Opcode::DISPATCH.0, "t": event.name, "s": event.seq, "d": event.data }).to_string())
                .collect(),
        )
    }

    pub fn outbound(&self, text: &str) -> Outbound {
        self.outbound_command(text, CommandOrigin::Client)
    }

    pub fn outbound_from_plugin(&self, text: &str) -> Outbound {
        self.outbound_command(text, CommandOrigin::Plugin)
    }

    fn outbound_command(&self, text: &str, origin: CommandOrigin) -> Outbound {
        let Ok(Value::Object(mut payload)) = serde_json::from_str::<Value>(text) else {
            return Outbound::Unchanged;
        };

        let Some(op) = payload
            .get("op")
            .and_then(Value::as_u64)
            .and_then(|op| u8::try_from(op).ok())
            .map(Opcode)
        else {
            return Outbound::Unchanged;
        };

        let mut command = GatewayCommand {
            op,
            data: payload.remove("d").unwrap_or(Value::Null),
        };

        let interested: Vec<&Slot> = self
            .wanting("wants_command", |plugin| plugin.wants_command(op))
            .collect();

        if origin == CommandOrigin::Client {
            for slot in &interested {
                slot.call("on_client_command", (), |plugin| {
                    plugin.on_client_command(&command)
                });
            }
        }

        let mut changed = false;

        if op == Opcode::IDENTIFY
            && command.data.get("compress").and_then(Value::as_bool) == Some(true)
        {
            command.data["compress"] = Value::Bool(false);
            changed = true;
        }

        if !interested.is_empty() {
            let session = self.session.read();
            let context = HookContext::new(&session);

            for slot in interested {
                changed = true;

                if slot.call("on_command", SendFlow::Forward, |plugin| {
                    plugin.on_command(context, &mut command)
                }) == SendFlow::Drop
                {
                    return Outbound::Drop;
                }
            }
        }

        if !changed {
            return Outbound::Unchanged;
        }

        payload.insert("op".into(), Value::from(command.op.0));
        payload.insert("d".into(), command.data);

        Outbound::Rewritten(Value::Object(payload).to_string())
    }

    pub fn request_target(&self, head: &mut RequestHead) -> bool {
        let before = (head.path.clone(), head.query.clone());

        for slot in self.slots.iter().filter(|slot| slot.is_active()) {
            if !slot.call("wants_request_target", false, |plugin| {
                plugin.wants_request_target(head)
            }) {
                continue;
            }

            let session = self.session.read();

            slot.call("on_request_target", (), |plugin| {
                plugin.on_request_target(HookContext::new(&session), head)
            });
        }

        (&head.path, &head.query) != (&before.0, &before.1)
    }

    pub fn open_link(&self, url: &str) -> String {
        let mut link = url.to_owned();

        let session = self.session();

        for slot in self.slots.iter().filter(|slot| slot.is_active()) {
            slot.call("on_open_link", (), |plugin| {
                plugin.on_open_link(HookContext::new(&session), &mut link)
            });
        }

        link
    }

    pub fn act(&self, id: &str, action: &str) -> Result<Value, ControlError> {
        let slot = self.slot(id)?;

        if !slot.is_active() {
            return Ok(Value::Null);
        }

        let session = self.session();
        let answer = slot.ask("on_action", &session, action, &Value::Null);

        Ok(answer.and_then(Result::ok).unwrap_or_default())
    }

    pub fn control(&self, id: &str, control: &str, input: &Value) -> Result<Value, ControlError> {
        let slot = self.slot(id)?;

        if !slot.is_active() {
            return Err(ControlError::Off { id: slot.meta.id });
        }

        let session = self.session();

        match slot.ask("on_control", &session, control, input) {
            Some(Ok(answer)) => Ok(answer),
            Some(Err(source)) => Err(ControlError::Control {
                plugin: slot.meta.id,
                control: control.to_owned(),
                source,
            }),
            None => Err(ControlError::Off { id: slot.meta.id }),
        }
    }

    pub fn query(&self, id: &str, question: &str) -> Result<Value, ControlError> {
        let slot = self.slot(id)?;

        if !slot.is_active() {
            return Ok(Value::Null);
        }

        let session = self.session.read();
        let answer = slot.ask("on_query", &session, question, &Value::Null);

        Ok(answer.and_then(Result::ok).unwrap_or_default())
    }

    pub fn request_headers(&self, head: &RequestHead, headers: &mut HeaderMap) {
        let session = self.session.read();
        let context = HookContext::new(&session);

        for slot in self.wanting("wants_request_headers", |plugin| {
            plugin.wants_request_headers(head)
        }) {
            slot.call("on_request_headers", (), |plugin| {
                plugin.on_request_headers(context, head, headers)
            });
        }
    }

    pub fn wants_request(&self, head: &RequestHead) -> bool {
        self.wanting("wants_request", |plugin| plugin.wants_request(head))
            .next()
            .is_some()
    }

    pub fn request(&self, request: &mut RestRequest) -> RequestStep {
        self.request_from(0, request)
    }

    pub fn request_fetched(
        &self,
        plugin: &str,
        request: &mut RestRequest,
        fetched: &[Fetched],
    ) -> RequestStep {
        let Some(index) = self.slots.iter().position(|slot| slot.meta.id == plugin) else {
            return self.request_from(self.slots.len(), request);
        };
        let slot = &self.slots[index];

        if slot.is_active() {
            let session = self.session.read();
            let context = HookContext::new(&session);

            let flow = slot.call("on_request_fetched", RequestFlow::Forward, |plugin| {
                plugin.on_request_fetched(context, request, fetched)
            });

            if let Some(step) = Self::stop_at(slot, flow) {
                return step;
            }
        }

        self.request_from(index + 1, request)
    }

    pub fn request_after(&self, plugin: &str, request: &mut RestRequest) -> RequestStep {
        let next = self
            .slots
            .iter()
            .position(|slot| slot.meta.id == plugin)
            .map_or(self.slots.len(), |index| index + 1);

        self.request_from(next, request)
    }

    fn stop_at(slot: &Slot, flow: RequestFlow) -> Option<RequestStep> {
        match flow {
            RequestFlow::Forward => None,
            RequestFlow::Respond(response) => Some(RequestStep::Respond(response)),
            RequestFlow::Fetch(fetches) => Some(RequestStep::Fetch {
                plugin: slot.meta.id,
                fetches,
            }),
        }
    }

    fn request_from(&self, start: usize, request: &mut RestRequest) -> RequestStep {
        let session = self.session.read();
        let context = HookContext::new(&session);
        let head = request.head.clone();

        let wanting = self.slots.iter().skip(start).filter(|slot| {
            slot.is_active()
                && slot.call("wants_request", false, |plugin| plugin.wants_request(&head))
        });

        for slot in wanting {
            let flow = slot.call("on_request", RequestFlow::Forward, |plugin| {
                plugin.on_request(context, request)
            });

            if let Some(step) = Self::stop_at(slot, flow) {
                return step;
            }
        }

        RequestStep::Forward
    }

    pub fn wants_response(&self, head: &RequestHead) -> bool {
        self.wanting("wants_response", |plugin| plugin.wants_response(head))
            .next()
            .is_some()
    }

    pub fn response(&self, head: &RequestHead, response: &mut RestResponse) {
        let session = self.session.read();
        let context = HookContext::new(&session);

        for slot in self.wanting("wants_response", |plugin| plugin.wants_response(head)) {
            slot.call("on_response", (), |plugin| {
                plugin.on_response(context, head, response)
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use vibecord_plugin_api::{PluginSettings, SyntheticResponse};

    use super::*;

    static PANICKY: PluginMeta = PluginMeta {
        id: "panicky",
        name: "Panicky",
        description: "",
        authors: &[],
        enabled_by_default: true,
        required: false,
        settings: &[],
        message_commands: &[],
        chat_commands: &[],
    };

    struct Panicky;

    impl Plugin for Panicky {
        fn meta(&self) -> &'static PluginMeta {
            &PANICKY
        }

        fn wants_dispatch(&self, _name: &str) -> bool {
            true
        }

        fn on_dispatch(
            &mut self,
            _context: HookContext<'_>,
            _event: &mut Dispatch,
        ) -> DispatchFlow {
            panic!("boom")
        }
    }

    static FUSSY: PluginMeta = PluginMeta {
        id: "fussy",
        name: "Fussy",
        description: "",
        authors: &[],
        enabled_by_default: true,
        required: false,
        settings: &[vibecord_plugin_api::SettingSpec::integer(
            "level", "Level.", 1, 0, 10,
        )],
        message_commands: &[],
        chat_commands: &[],
    };

    struct Fussy;

    impl Plugin for Fussy {
        fn meta(&self) -> &'static PluginMeta {
            &FUSSY
        }

        fn configure(&mut self, settings: &PluginSettings) {
            assert!(settings.integer("level") < 5, "too high");
        }
    }

    static FLAKY: PluginMeta = PluginMeta {
        id: "flaky",
        name: "Flaky",
        description: "",
        authors: &[],
        enabled_by_default: true,
        required: false,
        settings: &[vibecord_plugin_api::SettingSpec::integer(
            "level", "Level.", 1, 0, 10,
        )],
        message_commands: &[],
        chat_commands: &[],
    };

    #[derive(Default)]
    struct Flaky {
        level: i64,
        restored: i64,
        calls: u64,
    }

    impl Plugin for Flaky {
        fn meta(&self) -> &'static PluginMeta {
            &FLAKY
        }

        fn configure(&mut self, settings: &PluginSettings) {
            self.level = settings.integer("level");
        }

        fn restore(&mut self, saved: &Value) {
            self.restored = saved.as_i64().unwrap_or_default();
        }

        fn wants_dispatch(&self, _name: &str) -> bool {
            true
        }

        fn on_dispatch(&mut self, _context: HookContext<'_>, event: &mut Dispatch) -> DispatchFlow {
            assert!(event.name != "BOOM", "{}", "é".repeat(300));

            event.data = json!([self.level, self.restored, self.calls]);
            DispatchFlow::Forward
        }

        fn on_timer(&mut self, _context: HookContext<'_>) {
            self.calls += 1;
        }
    }

    fn flaky() -> PluginHost {
        let host = host(vec![Box::new(Flaky::default())]);

        assert!(host.set_rebuilder(
            |id| (id == "flaky").then(|| Box::new(Flaky::default()) as Box<dyn Plugin>),
            |_| Some(json!(7)),
        ));

        host
    }

    fn dispatched(host: &PluginHost, name: &str) -> Option<Value> {
        let text = json!({ "op": 0, "t": name, "s": 1, "d": null }).to_string();

        match host.inbound(&text) {
            Inbound::Unchanged => None,

            Inbound::Rewritten(events) => {
                Some(serde_json::from_str::<Value>(&events[0]).unwrap()["d"].take())
            }
        }
    }

    #[test]
    fn a_crashed_plugin_starts_again_once_with_its_settings_and_saved_state() {
        let host = flaky();

        host.update_setting("flaky", "level", &json!(4)).unwrap();
        dispatched(&host, "BOOM");

        let crashed = host.plugin("flaky").unwrap();
        let fault = crashed.fault.unwrap();

        assert!(crashed.faulted);
        assert_eq!(fault.hook, "on_dispatch");
        assert_eq!(fault.message, "é".repeat(FAULT_MESSAGE_LIMIT));
        assert!(fault.can_restart);

        let again = host.set_enabled("flaky", true).unwrap();

        assert!(!again.faulted);
        assert_eq!(again.fault, None);
        assert_eq!(dispatched(&host, "FINE"), Some(json!([4, 7, 0])));

        dispatched(&host, "BOOM");

        assert!(!host.plugin("flaky").unwrap().fault.unwrap().can_restart);
        assert_eq!(
            host.set_enabled("flaky", true).unwrap_err(),
            ControlError::StaysOff { id: "flaky" }
        );
        assert!(!host.set_enabled("flaky", false).unwrap().enabled);
    }

    #[test]
    fn work_queued_before_a_restart_does_not_reach_the_new_plugin() {
        let host = flaky();

        dispatched(&host, "BOOM");
        host.set_enabled("flaky", true).unwrap();
        host.timer_fired("flaky", FIRST_GENERATION);

        assert_eq!(dispatched(&host, "FINE"), Some(json!([1, 7, 0])));

        host.timer_fired("flaky", FIRST_GENERATION + 1);

        assert_eq!(dispatched(&host, "FINE"), Some(json!([1, 7, 1])));
    }

    #[test]
    fn without_a_way_to_rebuild_a_crashed_plugin_stays_off() {
        let host = host(vec![Box::new(Flaky::default())]);

        dispatched(&host, "BOOM");

        assert!(!host.plugin("flaky").unwrap().fault.unwrap().can_restart);
        assert!(host.set_enabled("flaky", true).is_err());
    }

    fn host(plugins: Vec<Box<dyn Plugin>>) -> PluginHost {
        PluginHost::new(
            plugins
                .into_iter()
                .map(|plugin| HostedPlugin {
                    settings: PluginSettings::defaults(plugin.meta().settings),
                    plugin,
                    enabled: true,
                })
                .collect(),
        )
    }

    #[test]
    fn uninteresting_dispatches_pass_through_byte_for_byte() {
        let host = host(vec![Box::new(vibecord_plugins::SilentTyping::default())]);

        assert_eq!(
            host.inbound(r#"{"op":0,"t":"TYPING_START","s":5,"d":{"x":1}}"#),
            Inbound::Unchanged
        );
        assert_eq!(host.inbound(r#"{"op":11,"d":null}"#), Inbound::Unchanged);
        assert_eq!(host.inbound("not json"), Inbound::Unchanged);
    }

    #[test]
    fn session_observes_ready_without_rewriting_it() {
        let host = host(Vec::new());

        assert_eq!(
            host.inbound(r#"{"op":0,"t":"READY","s":1,"d":{"user":{"id":"9","premium_type":2}}}"#),
            Inbound::Unchanged
        );
        assert_eq!(
            host.session().user_id,
            Some(vibecord_plugin_api::Snowflake(9))
        );
    }

    #[test]
    fn message_logger_turns_deletes_into_updates() {
        let host = host(vec![Box::new(vibecord_plugins::MessageLogger::default())]);

        host.inbound(r#"{"op":0,"t":"MESSAGE_CREATE","s":2,"d":{"id":"1","channel_id":"3","author":{"id":"4"},"content":"hey"}}"#);

        let Inbound::Rewritten(frames) =
            host.inbound(r#"{"op":0,"t":"MESSAGE_DELETE","s":3,"d":{"id":"1","channel_id":"3"}}"#)
        else {
            panic!("expected a rewrite");
        };

        let frame: Value = serde_json::from_str(&frames[0]).unwrap();

        assert_eq!(frame["t"], json!("MESSAGE_UPDATE"));
        assert_eq!(frame["s"], json!(3));
        assert!(
            frame["d"]["content"]
                .as_str()
                .unwrap()
                .starts_with("-# hey (deleted)")
        );
    }

    #[test]
    fn panicking_plugin_is_disabled_and_traffic_continues() {
        let host = host(vec![Box::new(Panicky)]);

        let first = host.inbound(r#"{"op":0,"t":"MESSAGE_CREATE","s":2,"d":{"id":"1"}}"#);
        let second = host.inbound(r#"{"op":0,"t":"MESSAGE_CREATE","s":3,"d":{"id":"2"}}"#);

        assert!(matches!(first, Inbound::Rewritten(ref frames) if frames.len() == 1));
        assert_eq!(second, Inbound::Unchanged);
        assert_eq!(host.enabled().count(), 0);
    }

    #[test]
    fn a_setting_that_makes_configure_panic_is_refused_and_not_kept() {
        let host = host(vec![Box::new(Fussy)]);

        let kept = host.update_setting("fussy", "level", &json!(3));
        let refused = host.update_setting("fussy", "level", &json!(7));

        let state = host.plugin("fussy").unwrap();

        assert!(kept.is_ok());
        assert!(matches!(
            refused,
            Err(ControlError::FaultedOnSetting { id: "fussy" })
        ));
        assert!(state.faulted);
        assert_eq!(state.settings.integer("level"), 3);
    }

    #[test]
    fn disabled_plugins_sit_out_until_enabled_at_runtime() {
        let host = PluginHost::new(vec![HostedPlugin {
            plugin: Box::new(vibecord_plugins::SilentTyping::default()),
            settings: PluginSettings::defaults(
                vibecord_plugins::SilentTyping::default().meta().settings,
            ),
            enabled: false,
        }]);
        let head = RequestHead {
            method: http::Method::POST,
            host: "discord.com".into(),
            path: "/api/v9/channels/1/typing".into(),
            query: None,
        };

        assert!(!host.wants_request(&head));
        assert_eq!(host.enabled().count(), 0);

        let state = host.set_enabled("silent-typing", true).unwrap();

        assert!(state.enabled);
        assert!(host.wants_request(&head));
        assert!(matches!(
            host.set_enabled("nope", true),
            Err(ControlError::UnknownPlugin { id }) if id == "nope"
        ));
    }

    #[test]
    fn controls_reach_a_running_plugin_and_refusals_say_why() {
        let host = host(vec![
            Box::new(vibecord_plugins::AnonymiseFileNames::default()),
            Box::new(vibecord_plugins::SilentTyping::default()),
        ]);
        let file = json!({ "filename": "a.png", "file_size": 3, "anonymise": false });

        let answer = host.control("anonymise-file-names", "file", &file);
        let unknown = host.control("anonymise-file-names", "rename", &file);
        let invalid = host.control("anonymise-file-names", "file", &json!("a.png"));
        let declined = host.control("silent-typing", "file", &file);

        host.set_enabled("anonymise-file-names", false).unwrap();

        let off = host.control("anonymise-file-names", "file", &file);

        assert_eq!(answer.unwrap()["anonymise"], json!(false));
        assert!(matches!(
            unknown,
            Err(ControlError::Control { plugin: "anonymise-file-names", control, source: ControlRefusal::UnknownControl })
                if control == "rename"
        ));
        assert!(matches!(
            invalid,
            Err(ControlError::Control {
                source: ControlRefusal::InvalidInput,
                ..
            })
        ));
        assert!(matches!(
            declined,
            Err(ControlError::Control {
                plugin: "silent-typing",
                source: ControlRefusal::UnknownControl,
                ..
            })
        ));
        assert!(matches!(
            off,
            Err(ControlError::Off {
                id: "anonymise-file-names"
            })
        ));
        assert!(matches!(
            host.control("nope", "file", &file),
            Err(ControlError::UnknownPlugin { .. })
        ));
    }

    #[test]
    fn questions_and_actions_a_plugin_will_not_take_answer_null() {
        let host = host(vec![
            Box::new(vibecord_plugins::AnonymiseFileNames::default()),
            Box::new(vibecord_plugins::SilentTyping::default()),
        ]);

        let marks = host.query("anonymise-file-names", "marks");
        let undeclared = host.act("silent-typing", "read_all");
        let malformed = host.query("anonymise-file-names", "file");

        host.set_enabled("anonymise-file-names", false).unwrap();

        let off = host.query("anonymise-file-names", "marks");

        assert!(marks.is_ok_and(|answer| !answer.is_null()));
        assert_eq!(undeclared, Ok(Value::Null));
        assert_eq!(malformed, Ok(Value::Null));
        assert_eq!(off, Ok(Value::Null));
    }

    #[test]
    fn a_required_plugin_refuses_to_be_turned_off() {
        let host = host(vec![Box::new(vibecord_plugins::NoTrack::new(
            &vibecord_surface::Surface::default(),
        ))]);

        assert!(matches!(
            host.set_enabled("no-track", false),
            Err(ControlError::Required { id }) if id == "no-track"
        ));
        assert!(host.plugin("no-track").unwrap().enabled);
        assert!(host.set_enabled("no-track", true).unwrap().enabled);
    }

    #[test]
    fn settings_update_reconfigures_the_running_plugin() {
        let host = host(vec![Box::new(vibecord_plugins::MessageLogger::default())]);

        host.update_setting("message-logger", "log_deletes", &json!(false))
            .unwrap();

        host.inbound(r#"{"op":0,"t":"MESSAGE_CREATE","s":2,"d":{"id":"1","channel_id":"3","author":{"id":"4"},"content":"hey"}}"#);

        assert_eq!(
            host.inbound(r#"{"op":0,"t":"MESSAGE_DELETE","s":3,"d":{"id":"1","channel_id":"3"}}"#),
            Inbound::Unchanged
        );
        assert!(matches!(
            host.update_setting("message-logger", "cache_size", &json!(1)),
            Err(ControlError::Setting { .. })
        ));
        assert_eq!(
            host.plugin("message-logger")
                .unwrap()
                .settings
                .integer("cache_size"),
            5000
        );
        assert_eq!(host.last_sequence(), Some(3));
    }

    #[test]
    fn identify_payload_compression_is_disabled() {
        let host = host(Vec::new());

        let Outbound::Rewritten(text) =
            host.outbound(r#"{"op":2,"d":{"token":"t","compress":true}}"#)
        else {
            panic!("expected a rewrite");
        };

        assert_eq!(
            serde_json::from_str::<Value>(&text).unwrap()["d"]["compress"],
            json!(false)
        );
        assert_eq!(host.outbound(r#"{"op":1,"d":5}"#), Outbound::Unchanged);
    }

    #[test]
    fn auto_dnd_judges_only_client_sent_presences_across_presence_plugins() {
        let host = host(vec![
            Box::new(vibecord_plugins::IgnoreActivities::default()),
            Box::new(vibecord_plugins::CustomRpc::default()),
            Box::new(vibecord_plugins::AutoDndWhilePlaying::default()),
        ]);

        host.update_setting("ignore-activities", "hidden_kinds", &json!(["playing"]))
            .unwrap();
        host.update_setting("custom-rpc", "name", &json!("Editing"))
            .unwrap();
        host.update_setting("custom-rpc", "activity_type", &json!("playing"))
            .unwrap();

        let unwrap_frame = |result: Outbound| match result {
            Outbound::Rewritten(text) => serde_json::from_str::<Value>(&text).unwrap(),
            other => panic!("expected a rewrite, got {other:?}"),
        };

        let with_game = json!({
            "op": 3,
            "d": {
                "status": "online",
                "since": 0,
                "afk": false,
                "activities": [{ "type": 0, "name": "Hades" }]
            }
        })
        .to_string();

        let hidden_game = unwrap_frame(host.outbound(&with_game));
        let activities = hidden_game["d"]["activities"].as_array().unwrap();

        assert_eq!(hidden_game["d"]["status"], json!("dnd"));
        assert!(
            !activities
                .iter()
                .any(|activity| activity["name"] == "Hades")
        );
        assert!(
            activities
                .iter()
                .any(|activity| activity["name"] == "Editing")
        );

        let plugin_without_game = json!({
            "op": 3,
            "d": {
                "status": "online",
                "since": 0,
                "afk": false,
                "activities": []
            }
        })
        .to_string();

        let resent_while_playing = unwrap_frame(host.outbound_from_plugin(&plugin_without_game));

        assert_eq!(resent_while_playing["d"]["status"], json!("dnd"));

        let without_game = unwrap_frame(host.outbound(&plugin_without_game));
        let activities = without_game["d"]["activities"].as_array().unwrap();

        assert_eq!(without_game["d"]["status"], json!("online"));
        assert!(
            activities
                .iter()
                .any(|activity| activity["name"] == "Editing")
        );

        let resent_with_game = unwrap_frame(host.outbound_from_plugin(&with_game));

        assert_eq!(resent_with_game["d"]["status"], json!("online"));
    }

    #[test]
    fn request_hooks_can_answer_locally() {
        let host = host(vec![Box::new(vibecord_plugins::SilentTyping::default())]);
        let head = RequestHead {
            method: http::Method::POST,
            host: "discord.com".into(),
            path: "/api/v9/channels/1/typing".into(),
            query: None,
        };

        assert!(host.wants_request(&head));
        assert_eq!(
            host.request(&mut RestRequest { head, body: None }),
            RequestStep::Respond(SyntheticResponse::no_content())
        );
    }

    static NOTIFYING: PluginMeta = PluginMeta {
        id: "notifying",
        ..PANICKY
    };

    #[derive(Default)]
    struct Notifying {
        restored: Option<Value>,
        pending: Vec<Effect>,
    }

    impl Plugin for Notifying {
        fn meta(&self) -> &'static PluginMeta {
            &NOTIFYING
        }

        fn restore(&mut self, saved: &Value) {
            self.restored = Some(saved.clone());
        }

        fn wants_dispatch(&self, _name: &str) -> bool {
            true
        }

        fn on_dispatch(&mut self, _context: HookContext<'_>, event: &mut Dispatch) -> DispatchFlow {
            self.pending
                .push(Effect::Notify(vibecord_plugin_api::Notice::new(
                    "seen",
                    event.name.clone(),
                )));
            self.pending.push(Effect::Save(json!({
                "restored": self.restored.clone(),
            })));
            DispatchFlow::Forward
        }

        fn take_effects(&mut self) -> Vec<Effect> {
            std::mem::take(&mut self.pending)
        }
    }

    #[derive(Default)]
    struct Collected(Mutex<Vec<(&'static str, Effect)>>);

    impl EffectSink for Collected {
        fn emit(&self, plugin: &'static PluginMeta, effect: Effect) {
            self.0.lock().push((plugin.id, effect));
        }
    }

    #[test]
    fn effects_reach_the_sink_and_saved_state_is_restored() {
        let sink = Arc::new(Collected::default());
        let host = PluginHost::with_effects(
            vec![HostedPlugin {
                plugin: Box::new(Notifying::default()),
                settings: PluginSettings::defaults(&[]),
                enabled: true,
            }],
            sink.clone(),
        );

        host.restore("notifying", &json!({ "version": 1 })).unwrap();
        host.inbound(r#"{"op":0,"t":"PING","s":1,"d":{}}"#);

        assert_eq!(
            *sink.0.lock(),
            vec![
                (
                    "notifying",
                    Effect::Notify(vibecord_plugin_api::Notice::new("seen", "PING"))
                ),
                (
                    "notifying",
                    Effect::Save(json!({ "restored": { "version": 1 } }))
                ),
            ]
        );
        assert!(host.restore("missing", &json!({})).is_err());
    }

    static PRODUCING: PluginMeta = PluginMeta {
        id: "producing",
        ..PANICKY
    };

    static STAMPING: PluginMeta = PluginMeta {
        id: "stamping",
        ..PANICKY
    };

    struct Stamping(&'static PluginMeta);

    impl Plugin for Stamping {
        fn meta(&self) -> &'static PluginMeta {
            self.0
        }

        fn wants_dispatch(&self, name: &str) -> bool {
            name == "MESSAGE_UPDATE"
        }

        fn on_dispatch(&mut self, _context: HookContext<'_>, event: &mut Dispatch) -> DispatchFlow {
            if let Some(stamps) = event.data["stamps"].as_array_mut() {
                stamps.push(json!(self.0.id));
            }

            DispatchFlow::Forward
        }

        fn on_chat_command(
            &mut self,
            _context: HookContext<'_>,
            _invocation: &ChatInvocation<'_>,
        ) -> CommandReply {
            CommandReply::text("pushed")
                .with_dispatch(Dispatch::new(
                    "MESSAGE_UPDATE",
                    None,
                    json!({ "stamps": [] }),
                ))
                .redrawing(json!({ "stamps": [] }))
        }

        fn on_background_fetched(
            &mut self,
            _context: HookContext<'_>,
            _fetched: &[Fetched],
        ) -> Vec<Dispatch> {
            vec![Dispatch::new(
                "MESSAGE_UPDATE",
                None,
                json!({ "stamps": [] }),
            )]
        }
    }

    static EARLIER: PluginMeta = PluginMeta {
        id: "earlier",
        ..PANICKY
    };

    #[test]
    fn replies_pass_every_other_plugin_redraws_all_and_background_dispatches_the_later_ones() {
        let host = host(vec![
            Box::new(Stamping(&EARLIER)),
            Box::new(Stamping(&PRODUCING)),
            Box::new(Stamping(&STAMPING)),
        ]);
        let invocation = ChatInvocation {
            command: "any",
            channel_id: vibecord_plugin_api::Snowflake(1),
            guild_id: None,
            options: &[],
        };

        let reply = host.run_chat_command("producing", &invocation).unwrap();
        let pushed = host.background_fetched("producing", FIRST_GENERATION, &[]);

        assert_eq!(
            reply.dispatches[0].data["stamps"],
            json!(["earlier", "stamping"])
        );
        assert_eq!(
            reply.dispatches[1].data["stamps"],
            json!(["earlier", "producing", "stamping"])
        );
        assert!(reply.redraws.is_empty());
        assert_eq!(pushed[0].data["stamps"], json!(["stamping"]));

        host.set_enabled("stamping", false).unwrap();

        assert_eq!(
            host.background_fetched("producing", FIRST_GENERATION, &[])[0].data["stamps"],
            json!([])
        );
    }

    static ONE_SHOT: PluginMeta = PluginMeta {
        id: "one-shot",
        ..PANICKY
    };

    static MANDATORY: PluginMeta = PluginMeta {
        id: "mandatory",
        required: true,
        ..PANICKY
    };

    struct SelfStopping {
        meta: &'static PluginMeta,
        pending: Vec<Effect>,
    }

    impl Plugin for SelfStopping {
        fn meta(&self) -> &'static PluginMeta {
            self.meta
        }

        fn wants_dispatch(&self, _name: &str) -> bool {
            true
        }

        fn on_dispatch(
            &mut self,
            _context: HookContext<'_>,
            _event: &mut Dispatch,
        ) -> DispatchFlow {
            self.pending.push(Effect::TurnOff);
            DispatchFlow::Forward
        }

        fn take_effects(&mut self) -> Vec<Effect> {
            std::mem::take(&mut self.pending)
        }
    }

    #[test]
    fn turn_off_disables_the_plugin_at_once_and_leaves_required_plugins_on() {
        let host = host(vec![
            Box::new(SelfStopping {
                meta: &ONE_SHOT,
                pending: Vec::new(),
            }),
            Box::new(SelfStopping {
                meta: &MANDATORY,
                pending: Vec::new(),
            }),
        ]);
        let (sender, mut receiver) = mpsc::channel(4);

        host.route_background_work(sender);
        host.inbound(r#"{"op":0,"t":"PING","s":1,"d":{}}"#);

        assert!(!host.plugin("one-shot").unwrap().enabled);
        assert!(host.plugin("mandatory").unwrap().enabled);
        assert!(matches!(
            receiver.try_recv(),
            Ok(BackgroundWork::Switched { plugin: "one-shot" })
        ));
        assert!(receiver.try_recv().is_err());
    }
}
