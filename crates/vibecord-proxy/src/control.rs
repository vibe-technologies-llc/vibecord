use std::{
    fs, io,
    os::unix::fs::{DirBuilderExt, FileTypeExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::Arc,
};

use parking_lot::Mutex;
use serde_json::Value;
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{UnixListener, UnixStream},
};
use tracing::{debug, info, warn};
use vibecord_control::{
    AboutView, ChoiceOption, MAX_LINE, MenuEntry, MenuIcon, PluginView, Refusal, Request, Response,
    Saved, SettingKindView, SettingView,
};
use vibecord_plugin_api::{ControlRefusal, Fetch, Fetched, SettingKind, Snowflake, Timestamp};

use crate::{
    App, ControlError, Interaction, PluginState, Shared, StoreError,
    app::{Origin, describe},
    exchange::deliver,
    fetch::{self, DiscordSession, Fetcher},
};

const DIRECTORY_MODE: u32 = 0o700;
const SOCKET_MODE: u32 = 0o600;

#[derive(Debug, thiserror::Error)]
pub enum ControlSocketError {
    #[error("creating the control socket directory {path} failed")]
    Directory {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("{path} exists and is not a socket, so it was left alone")]
    NotASocket { path: PathBuf },
    #[error("removing the stale control socket {path} failed")]
    RemoveStale {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("binding the control socket {path} failed")]
    Bind {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("restricting the control socket {path} to its owner failed")]
    Permissions {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("accepting a control connection failed")]
    Accept(#[source] io::Error),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct About {
    pub version: String,
    pub inject: bool,
    pub config_file: PathBuf,
    pub data_dir: PathBuf,
}

impl About {
    fn view(&self) -> AboutView {
        AboutView {
            version: self.version.clone(),
            inject: self.inject,
            config_file: self.config_file.clone(),
            data_dir: self.data_dir.clone(),
        }
    }
}

pub struct ControlServer {
    listener: UnixListener,
    path: PathBuf,
    state: Arc<ControlState>,
}

pub(crate) struct ControlState {
    pub shared: Arc<Shared>,
    pub about: Mutex<About>,
}

impl ControlServer {
    pub(crate) fn bind(
        path: &Path,
        shared: Arc<Shared>,
        about: About,
    ) -> Result<Self, ControlSocketError> {
        if let Some(directory) = path.parent() {
            fs::DirBuilder::new()
                .recursive(true)
                .mode(DIRECTORY_MODE)
                .create(directory)
                .map_err(|source| ControlSocketError::Directory {
                    path: directory.to_owned(),
                    source,
                })?;
        }

        remove_stale(path)?;

        let listener = UnixListener::bind(path).map_err(|source| ControlSocketError::Bind {
            path: path.to_owned(),
            source,
        })?;

        fs::set_permissions(path, fs::Permissions::from_mode(SOCKET_MODE)).map_err(|source| {
            ControlSocketError::Permissions {
                path: path.to_owned(),
                source,
            }
        })?;

        Ok(Self {
            listener,
            path: path.to_owned(),
            state: Arc::new(ControlState {
                shared,
                about: Mutex::new(about),
            }),
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub async fn run(self) -> Result<(), ControlSocketError> {
        info!(path = %self.path.display(), "control socket listening");

        loop {
            let (stream, _) = self
                .listener
                .accept()
                .await
                .map_err(ControlSocketError::Accept)?;
            let state = Arc::clone(&self.state);

            tokio::spawn(async move {
                if let Err(error) = serve(stream, &state).await {
                    debug!(%error, "control connection ended with an error");
                }
            });
        }
    }
}

fn remove_stale(path: &Path) -> Result<(), ControlSocketError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_socket() => {
            fs::remove_file(path).map_err(|source| ControlSocketError::RemoveStale {
                path: path.to_owned(),
                source,
            })
        }

        Ok(_) => Err(ControlSocketError::NotASocket {
            path: path.to_owned(),
        }),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(source) => Err(ControlSocketError::RemoveStale {
            path: path.to_owned(),
            source,
        }),
    }
}

async fn serve(stream: UnixStream, state: &ControlState) -> io::Result<()> {
    let (reader, mut writer) = stream.into_split();
    let mut reader = BufReader::new(reader);
    let mut line = String::new();

    loop {
        line.clear();

        let read = (&mut reader)
            .take(MAX_LINE as u64 + 1)
            .read_line(&mut line)
            .await?;

        if read == 0 {
            return Ok(());
        }

        let too_long = !line.ends_with('\n') && read > MAX_LINE;

        let response = if too_long {
            Response::Refused {
                refusal: Refusal::RequestTooLong { limit: MAX_LINE },
            }
        } else {
            match serde_json::from_str::<Request>(&line) {
                Ok(request) => answer(state, request),
                Err(error) => Response::Refused {
                    refusal: Refusal::MalformedRequest {
                        detail: error.to_string(),
                    },
                },
            }
        };

        let mut encoded = serde_json::to_vec(&response).map_err(io::Error::other)?;

        encoded.push(b'\n');
        writer.write_all(&encoded).await?;

        if too_long {
            return Ok(());
        }
    }
}

pub(crate) fn answer(state: &ControlState, request: Request) -> Response {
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
                about: state.about.lock().view(),
            };
        }

        Request::SetInject { enabled } => {
            let saved = shared.app.set_inject(enabled);
            let mut about = state.about.lock();

            if saved.is_ok() {
                about.inject = enabled;
            }

            return Response::Injected {
                about: about.view(),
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
        ControlError::Off { id } | ControlError::FaultedOnSetting { id } => Refusal::PluginOff {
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
