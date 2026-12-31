#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;

use std::{fmt::Debug, path::PathBuf, sync::Arc};

use parking_lot::Mutex;
use serde_json::Value;
use tracing::{debug, warn};
use vibecord_control::{
    AboutView, ChoiceOption, FaultView, MenuEntry, MenuIcon, PluginView, Refusal, Request,
    Response, Saved, SettingKindView, SettingView, SyncView, UpdateView,
};
use vibecord_plugin_api::{ControlRefusal, Fetch, Fetched, SettingKind, Snowflake, Timestamp};

#[cfg(unix)]
pub use self::unix::{ControlServer, ControlSocketError};
#[cfg(windows)]
pub use self::windows::{ControlServer, ControlSocketError};
use crate::{
    App, ControlError, Interaction, PluginState, Shared, StoreError,
    app::{Origin, describe},
    exchange::deliver,
    fetch::{self, DiscordSession, Fetcher},
};

pub trait Updates: Send + Sync {
    fn view(&self) -> Option<UpdateView>;
    fn set_automatic(&self, enabled: bool);
    fn start(&self);
}

#[derive(Clone, Copy, Debug, Default)]
pub struct NoUpdates;

impl Updates for NoUpdates {
    fn view(&self) -> Option<UpdateView> {
        None
    }

    fn set_automatic(&self, _enabled: bool) {}

    fn start(&self) {}
}

pub trait SyncReport: Debug + Send + Sync {
    fn view(&self) -> Option<SyncView>;
}

#[derive(Clone, Copy, Debug, Default)]
pub struct NoSync;

impl SyncReport for NoSync {
    fn view(&self) -> Option<SyncView> {
        None
    }
}

#[derive(Clone, Debug)]
pub struct About {
    pub version: String,
    pub inject: bool,
    pub config_file: PathBuf,
    pub data_dir: PathBuf,
    pub sync: Arc<dyn SyncReport>,
}

impl About {
    fn view(&self, updates: &dyn Updates) -> AboutView {
        AboutView {
            version: self.version.clone(),
            inject: self.inject,
            config_file: self.config_file.clone(),
            data_dir: self.data_dir.clone(),
            update: updates.view(),
            sync: self.sync.view(),
        }
    }
}

pub struct Control {
    shared: Arc<Shared>,
    about: Mutex<About>,
    updates: Arc<dyn Updates>,
}

impl Control {
    pub(crate) fn new(shared: Arc<Shared>, about: About, updates: Arc<dyn Updates>) -> Self {
        Self {
            shared,
            about: Mutex::new(about),
            updates,
        }
    }

    pub fn request(&self, request: Request) -> Response {
        answer(self, request)
    }
}

fn answer(state: &Control, request: Request) -> Response {
    let shared = &state.shared;
    let host = &shared.plugins;

    let changed = match request {
        Request::List => {
            return Response::Plugins {
                plugins: host.plugins().iter().map(view).collect(),
            };
        }

        Request::SetEnabled { plugin, enabled } => shared.app.set_enabled(host, &plugin, enabled),

        Request::SetValue { plugin, key, value } => {
            shared.app.set_value(host, &plugin, &key, &value)
        }

        Request::OpenLink { url } => {
            return Response::Link {
                url: host.open_link(&url),
            };
        }

        Request::Query { plugin, question } => match host.query(&plugin, &question) {
            Ok(answer) => return Response::Answer { answer },

            Err(error) => {
                return Response::Refused {
                    refusal: refusal(error),
                };
            }
        },
        Request::Act { plugin, action } => match host.act(&plugin, &action) {
            Ok(answer) => return Response::Answer { answer },

            Err(error) => {
                return Response::Refused {
                    refusal: refusal(error),
                };
            }
        },

        Request::Control {
            plugin,
            control,
            input,
        } => {
            return match host.control(&plugin, &control, &input) {
                Ok(answer) => Response::Answer { answer },
                Err(error) => Response::Refused {
                    refusal: refusal(error),
                },
            };
        }

        Request::MenuEntries { message } => {
            return Response::Entries {
                entries: host
                    .menu_entries(Snowflake(message))
                    .into_iter()
                    .map(|(plugin, command)| MenuEntry {
                        plugin: plugin.to_owned(),
                        command: command.name.to_owned(),
                        icon: command.icon.map(menu_icon),
                    })
                    .collect(),
            };
        }

        Request::RunMessageCommand {
            plugin,
            command,
            guild,
            channel,
            message,
        } => {
            let target = MenuTarget {
                guild: guild.map(Snowflake),
                channel: Snowflake(channel),
                message: Snowflake(message),
            };

            return match menu_command(shared, &plugin, &command, target) {
                Ok(()) => Response::Started,
                Err(refusal) => Response::Refused { refusal },
            };
        }

        Request::About => {
            return Response::About {
                about: state.about.lock().view(state.updates.as_ref()),
            };
        }

        Request::Update => {
            state.updates.start();

            return Response::About {
                about: state.about.lock().view(state.updates.as_ref()),
            };
        }

        Request::SetAutomaticUpdates { enabled } => {
            let saved = shared.app.set_automatic_updates(enabled);

            state.updates.set_automatic(enabled);

            return Response::UpdatesSet {
                about: state.about.lock().view(state.updates.as_ref()),
                saved: saved_view(saved),
            };
        }

        Request::SetInject { enabled } => {
            let saved = shared.app.set_inject(enabled);
            let mut about = state.about.lock();

            if saved.is_ok() {
                about.inject = enabled;
            }

            return Response::Injected {
                about: about.view(state.updates.as_ref()),
                saved: saved_view(saved),
            };
        }
    };

    match changed {
        Ok((state, saved)) => Response::Changed {
            plugin: view(&state),
            saved: saved_view(saved),
        },
        Err(error) => Response::Refused {
            refusal: refusal(error),
        },
    }
}

#[derive(Clone, Copy, Debug)]
struct MenuTarget {
    guild: Option<Snowflake>,
    channel: Snowflake,
    message: Snowflake,
}

fn menu_command(
    shared: &Arc<Shared>,
    plugin: &str,
    command: &str,
    target: MenuTarget,
) -> Result<(), Refusal> {
    let state = shared.plugins.plugin(plugin).map_err(refusal)?;

    if !state.enabled || state.faulted {
        return Err(Refusal::PluginOff {
            plugin: plugin.to_owned(),
        });
    }

    let Some(declared) = state
        .meta
        .message_commands
        .iter()
        .find(|declared| declared.name == command)
    else {
        return Err(Refusal::UnknownCommand {
            plugin: plugin.to_owned(),
            command: command.to_owned(),
        });
    };

    tokio::spawn(run_menu_command(
        Arc::clone(shared),
        state.meta.id,
        declared.name,
        target,
    ));

    Ok(())
}

async fn fetch_target(
    shared: &Arc<Shared>,
    plugin: &'static str,
    session: Option<DiscordSession>,
    channel: Snowflake,
    message: Snowflake,
) -> Option<Value> {
    if session.is_none() {
        warn!(
            plugin,
            "a menu entry was clicked before Phoenix sent an API request, so the message is not fetched"
        );
    }

    let route = format!(
        "/channels/{channel}/messages?{}",
        fetch::target_query(message)
    );
    let fetched = Fetcher::new(Arc::clone(shared), plugin, session)
        .run_all(vec![Fetch::discord(http::Method::GET, route)])
        .await;
    let page = fetched.first().and_then(Fetched::success_json)?;

    fetch::target_in(serde_json::from_value(page).ok()?, message)
}

async fn run_menu_command(
    shared: Arc<Shared>,
    plugin: &'static str,
    command: &'static str,
    target: MenuTarget,
) {
    let session = shared.latest_session.lock().clone();
    let interaction = Interaction::MessageCommand {
        origin: Origin {
            channel_id: target.channel,
            guild_id: target.guild,
            nonce: None,
        },
        name: command.to_owned(),
        target: target.message,
    };

    let found = match App::message_to_fetch(&interaction, &shared.plugins) {
        Some((channel, message)) => {
            fetch_target(&shared, plugin, session.clone(), channel, message).await
        }

        None => None,
    };

    debug!(
        plugin,
        command,
        found_target = found.is_some(),
        "running a menu entry"
    );

    let answer = shared.app.respond(
        &interaction,
        found.as_ref(),
        &shared.plugins,
        Timestamp::now(),
    );

    deliver(shared, answer, session).await;
}

fn saved_view(saved: Result<(), StoreError>) -> Saved {
    match saved {
        Ok(()) => Saved::ToConfig,
        Err(error) => Saved::SessionOnly {
            detail: describe(error.as_ref()),
        },
    }
}

fn menu_icon(icon: vibecord_plugin_api::MenuIcon) -> MenuIcon {
    match icon {
        vibecord_plugin_api::MenuIcon::Edit => MenuIcon::Edit,
        vibecord_plugin_api::MenuIcon::Delete => MenuIcon::Delete,
        vibecord_plugin_api::MenuIcon::Translate => MenuIcon::Translate,
        vibecord_plugin_api::MenuIcon::Hide => MenuIcon::Hide,
    }
}

fn refusal(error: ControlError) -> Refusal {
    let detail = describe(&error);

    match error {
        ControlError::UnknownPlugin { id } => Refusal::UnknownPlugin { plugin: id },
        ControlError::Required { id } => Refusal::RequiredPlugin {
            plugin: id.to_owned(),
        },
        ControlError::Setting { plugin, source } => Refusal::InvalidValue {
            plugin: plugin.to_owned(),
            key: source.key().to_owned(),
            detail,
        },
        ControlError::Off { id }
        | ControlError::StaysOff { id }
        | ControlError::FaultedOnSetting { id } => Refusal::PluginOff {
            plugin: id.to_owned(),
        },
        ControlError::Control {
            plugin,
            control,
            source: ControlRefusal::UnknownControl,
        } => Refusal::UnknownControl {
            plugin: plugin.to_owned(),
            control,
        },
        ControlError::Control {
            plugin,
            control,
            source: ControlRefusal::InvalidInput,
        } => Refusal::InvalidControlInput {
            plugin: plugin.to_owned(),
            control,
        },
    }
}

fn view(state: &PluginState) -> PluginView {
    PluginView {
        id: state.meta.id.to_owned(),
        name: state.meta.name.to_owned(),
        description: state.meta.description.to_owned(),
        enabled: state.enabled,
        required: state.meta.required,
        faulted: state.faulted,
        fault: state.fault.as_ref().map(|fault| FaultView {
            hook: fault.hook.to_owned(),
            message: fault.message.clone(),
            can_restart: fault.can_restart,
        }),
        settings: state
            .meta
            .settings
            .iter()
            .map(|spec| SettingView {
                key: spec.key.to_owned(),
                description: spec.description.to_owned(),
                kind: kind_view(&spec.kind),
                value: state
                    .settings
                    .get(spec.key)
                    .map_or(Value::Null, |value| value.to_json()),
                shown: state.settings.shown(spec.key),
            })
            .collect(),
    }
}

fn kind_view(kind: &SettingKind) -> SettingKindView {
    let options = || {
        kind.options()
            .iter()
            .map(|(value, label)| ChoiceOption {
                value: (*value).to_owned(),
                label: (*label).to_owned(),
            })
            .collect()
    };

    match *kind {
        SettingKind::Bool { default } => SettingKindView::Bool { default },

        SettingKind::Integer { default, min, max } => {
            SettingKindView::Integer { min, max, default }
        }

        SettingKind::Text { default, .. } => SettingKindView::Text {
            default: default.to_owned(),
        },
        SettingKind::Choice { default, .. } => SettingKindView::Choice {
            default: default.to_owned(),
            options: options(),
        },
        SettingKind::List { default, .. } => SettingKindView::List {
            default: default.iter().map(|item| (*item).to_owned()).collect(),
            options: options(),
        },
    }
}
