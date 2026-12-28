#[cfg(unix)]
use std::{
    io::{BufRead, BufReader, Write},
    os::unix::{fs::PermissionsExt, net::UnixStream},
    path::Path,
    time::Duration,
};
use std::{path::PathBuf, sync::Arc};

use parking_lot::Mutex;
use serde_json::json;
use vibecord_control::{AboutView, FaultView, Refusal, Request, Response, Saved};
#[cfg(unix)]
use vibecord_control::{Client, SettingKindView};
use vibecord_plugin_api::{Plugin, PluginMeta, PluginSettings, SettingValue};
use vibecord_proxy::{
    About, CertificateAuthority, HostedPlugin, NoSync, NoUpdates, PluginHost, Proxy, Resolver,
    SettingsChange, SettingsStore, StoreError, Upstream,
};
use vibecord_surface::Surface;

#[cfg(unix)]
const TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, PartialEq)]
enum Recorded {
    Enabled(String, bool),
    Value(String, String, SettingValue),
    Inject(bool),
    AutomaticUpdates(bool),
}

#[derive(Clone, Default)]
struct RecordingStore {
    saved: Arc<Mutex<Vec<Recorded>>>,
    failing: bool,
}

#[derive(Debug, thiserror::Error)]
#[error("the config file is read-only")]
struct ReadOnly;

impl SettingsStore for RecordingStore {
    fn save(&self, change: SettingsChange<'_>) -> Result<(), StoreError> {
        if self.failing {
            return Err(Box::new(ReadOnly));
        }

        self.saved.lock().push(match change {
            SettingsChange::Enabled { plugin, enabled } => {
                Recorded::Enabled(plugin.to_owned(), enabled)
            }

            SettingsChange::Value { plugin, key, value } => {
                Recorded::Value(plugin.to_owned(), key.to_owned(), value.clone())
            }

            SettingsChange::Inject { enabled } => Recorded::Inject(enabled),
            SettingsChange::AutomaticUpdates { enabled } => Recorded::AutomaticUpdates(enabled),
        });

        Ok(())
    }
}

#[cfg(unix)]
struct Socket {
    path: PathBuf,
}

#[cfg(unix)]
impl Socket {
    fn new(name: &str) -> Self {
        Self {
            path: std::env::temp_dir()
                .join(format!("vibecord-control-{name}-{}", std::process::id()))
                .join("control.sock"),
        }
    }
}

#[cfg(unix)]
impl Drop for Socket {
    fn drop(&mut self) {
        if let Some(directory) = self.path.parent() {
            let _ = std::fs::remove_dir_all(directory);
        }
    }
}

fn hosted(plugin: Box<dyn Plugin>, enabled: bool) -> HostedPlugin {
    let settings = PluginSettings::defaults(plugin.meta().settings);

    HostedPlugin {
        plugin,
        settings,
        enabled,
    }
}

fn about_view(inject: bool) -> AboutView {
    let about = about();

    AboutView {
        version: about.version,
        inject,
        config_file: about.config_file,
        data_dir: about.data_dir,
        update: None,
        sync: None,
    }
}

fn about() -> About {
    About {
        version: "1.2.3".to_owned(),
        inject: true,
        config_file: PathBuf::from("/home/kim/.config/vibecord/config.toml"),
        data_dir: PathBuf::from("/home/kim/.local/share/vibecord"),
        sync: Arc::new(NoSync),
    }
}

async fn proxy(store: RecordingStore) -> Proxy {
    let surface = Surface::default();
    let authority = CertificateAuthority::ephemeral(surface.certificate_domains()).unwrap();

    let plugins = PluginHost::new(vec![
        hosted(Box::new(vibecord_plugins::SilentTyping::default()), true),
        hosted(Box::new(vibecord_plugins::MessageLogger::default()), false),
        hosted(
            Box::new(vibecord_plugins::AutoDndWhilePlaying::default()),
            false,
        ),
        hosted(Box::new(vibecord_plugins::OpenInApp::default()), true),
        hosted(Box::new(vibecord_plugins::CallTimer::default()), true),
        hosted(
            Box::new(vibecord_plugins::AnonymiseFileNames::default()),
            true,
        ),
    ]);

    Proxy::bind(
        "127.0.0.1:0".parse().unwrap(),
        authority,
        Upstream::public(Resolver::System),
        plugins,
        Box::new(store),
        surface,
    )
    .await
    .unwrap()
}

#[cfg(unix)]
async fn start(path: &Path, store: RecordingStore) {
    let proxy = proxy(store).await;
    let control = proxy
        .bind_control(path, about(), Arc::new(NoUpdates))
        .unwrap();

    tokio::spawn(control.run());
}

#[tokio::test]
async fn local_controls_share_live_settings_and_refusals_without_a_socket() {
    let store = RecordingStore::default();
    let proxy = proxy(store.clone()).await;
    let control = proxy.control(about(), Arc::new(NoUpdates));
    let observer = proxy.control(about(), Arc::new(NoUpdates));

    assert_eq!(
        control.request(Request::About),
        Response::About {
            about: about_view(true)
        }
    );

    let plugin = "call-timer".to_owned();
    let key = "seconds".to_owned();

    assert!(matches!(
        control.request(Request::SetValue {
            plugin: plugin.clone(),
            key: key.clone(),
            value: json!(42),
        }),
        Response::Refused {
            refusal: Refusal::InvalidValue { .. }
        }
    ));
    assert!(store.saved.lock().is_empty());
    assert!(matches!(
        control.request(Request::SetValue {
            plugin: plugin.clone(),
            key: key.clone(),
            value: json!(false),
        }),
        Response::Changed {
            saved: Saved::ToConfig,
            ..
        }
    ));

    let Response::Plugins { plugins } = observer.request(Request::List) else {
        panic!("expected the plugin list");
    };
    let timer = plugins.iter().find(|item| item.id == plugin).unwrap();

    assert_eq!(timer.settings[0].value, json!(false));
    assert_eq!(
        *store.saved.lock(),
        [Recorded::Value(plugin, key, SettingValue::Bool(false))]
    );
}

#[cfg(unix)]
async fn client(path: &Path) -> Client {
    let path = path.to_owned();

    tokio::task::spawn_blocking(move || Client::connect(&path, TIMEOUT).unwrap())
        .await
        .unwrap()
}

#[cfg(unix)]
async fn send(mut client: Client, request: Request) -> (Client, Response) {
    tokio::task::spawn_blocking(move || {
        let response = client.send(&request).unwrap();

        (client, response)
    })
    .await
    .unwrap()
}

#[cfg(unix)]
#[tokio::test]
async fn lists_every_plugin_with_its_settings() {
    let socket = Socket::new("list");

    start(&socket.path, RecordingStore::default()).await;

    let client = client(&socket.path).await;
    let (_, response) = send(client, Request::List).await;

    let Response::Plugins { plugins } = response else {
        panic!("expected plugins, got {response:?}");
    };
    let ids: Vec<&str> = plugins.iter().map(|plugin| plugin.id.as_str()).collect();
    let auto_dnd = &plugins[2];
    let status = auto_dnd
        .settings
        .iter()
        .find(|setting| setting.key == "status")
        .unwrap();

    assert_eq!(
        ids,
        [
            "silent-typing",
            "message-logger",
            "auto-dnd-while-playing",
            "open-in-app",
            "call-timer",
            "anonymise-file-names"
        ]
    );
    assert!(plugins[0].enabled);
    assert!(!plugins[1].enabled);
    assert!(matches!(
        &status.kind,
        SettingKindView::Choice { options, .. } if options.iter().any(|option| option.value == "idle")
    ));
    assert!(status.value.is_string());
}

#[cfg(unix)]
#[tokio::test]
async fn changes_apply_to_the_session_and_are_saved() {
    let socket = Socket::new("change");
    let store = RecordingStore::default();

    start(&socket.path, store.clone()).await;

    let client = client(&socket.path).await;
    let (client, enabled) = send(
        client,
        Request::SetEnabled {
            plugin: "message-logger".to_owned(),
            enabled: true,
        },
    )
    .await;
    let (client, valued) = send(
        client,
        Request::SetValue {
            plugin: "auto-dnd-while-playing".to_owned(),
            key: "status".to_owned(),
            value: json!("idle"),
        },
    )
    .await;
    let (_, listed) = send(client, Request::List).await;

    assert!(matches!(
        enabled,
        Response::Changed { ref plugin, saved: Saved::ToConfig } if plugin.enabled
    ));
    assert!(matches!(
        valued,
        Response::Changed {
            saved: Saved::ToConfig,
            ..
        }
    ));
    assert!(matches!(
        listed,
        Response::Plugins { ref plugins } if plugins[1].enabled
    ));
    assert_eq!(
        *store.saved.lock(),
        [
            Recorded::Enabled("message-logger".to_owned(), true),
            Recorded::Value(
                "auto-dnd-while-playing".to_owned(),
                "status".to_owned(),
                SettingValue::Text("idle".to_owned())
            ),
        ]
    );
}

#[cfg(unix)]
#[tokio::test]
async fn refuses_bad_changes_and_reports_a_failed_save() {
    let socket = Socket::new("refuse");
    let store = RecordingStore {
        failing: true,
        ..RecordingStore::default()
    };

    start(&socket.path, store).await;

    let client = client(&socket.path).await;
    let (client, unknown) = send(
        client,
        Request::SetEnabled {
            plugin: "nope".to_owned(),
            enabled: true,
        },
    )
    .await;
    let (client, invalid) = send(
        client,
        Request::SetValue {
            plugin: "auto-dnd-while-playing".to_owned(),
            key: "status".to_owned(),
            value: json!("toaster"),
        },
    )
    .await;
    let (_, unsaved) = send(
        client,
        Request::SetEnabled {
            plugin: "silent-typing".to_owned(),
            enabled: false,
        },
    )
    .await;

    assert_eq!(
        unknown,
        Response::Refused {
            refusal: Refusal::UnknownPlugin {
                plugin: "nope".to_owned()
            }
        }
    );
    assert!(matches!(
        invalid,
        Response::Refused { refusal: Refusal::InvalidValue { ref key, .. } } if key == "status"
    ));
    assert!(matches!(
        unsaved,
        Response::Changed { ref plugin, saved: Saved::SessionOnly { ref detail } }
            if !plugin.enabled && detail.contains("read-only")
    ));
}

#[cfg(unix)]
#[tokio::test]
async fn reports_vibecord_and_saves_the_in_client_switch() {
    let socket = Socket::new("about");
    let store = RecordingStore::default();
    let failing = RecordingStore {
        failing: true,
        ..RecordingStore::default()
    };
    let refused = Socket::new("about-refused");

    start(&socket.path, store.clone()).await;
    start(&refused.path, failing).await;

    let client = client(&socket.path).await;
    let (client, before) = send(client, Request::About).await;
    let (client, turned_off) = send(client, Request::SetInject { enabled: false }).await;
    let (_, after) = send(client, Request::About).await;
    let (_, unsaved) = send(
        self::client(&refused.path).await,
        Request::SetInject { enabled: false },
    )
    .await;

    let off = about_view(false);

    assert_eq!(
        before,
        Response::About {
            about: about_view(true)
        }
    );
    assert_eq!(
        turned_off,
        Response::Injected {
            about: off.clone(),
            saved: Saved::ToConfig
        }
    );
    assert_eq!(after, Response::About { about: off });
    assert_eq!(*store.saved.lock(), [Recorded::Inject(false)]);
    assert!(matches!(
        unsaved,
        Response::Injected { ref about, saved: Saved::SessionOnly { .. } } if about.inject
    ));
}

#[cfg(unix)]
#[tokio::test]
async fn answers_malformed_lines_and_keeps_the_socket_private() {
    let socket = Socket::new("malformed");

    start(&socket.path, RecordingStore::default()).await;

    let path = socket.path.clone();
    let reply = tokio::task::spawn_blocking(move || {
        let mut stream = UnixStream::connect(&path).unwrap();

        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let mut line = String::new();

        stream.write_all(b"{\"op\":\"explode\"}\n").unwrap();
        reader.read_line(&mut line).unwrap();

        line
    })
    .await
    .unwrap();
    let mode = std::fs::metadata(&socket.path)
        .unwrap()
        .permissions()
        .mode()
        & 0o777;

    assert!(matches!(
        serde_json::from_str::<Response>(&reply).unwrap(),
        Response::Refused {
            refusal: Refusal::MalformedRequest { .. }
        }
    ));
    assert_eq!(mode, 0o600);
}

#[cfg(unix)]
#[tokio::test]
async fn links_are_handed_to_the_plugins_before_they_open() {
    let socket = Socket::new("open-link");

    start(&socket.path, RecordingStore::default()).await;

    let mut client = client(&socket.path).await;

    let (spotify, other) = tokio::task::spawn_blocking(move || {
        let spotify = client
            .open_link("https://open.spotify.com/track/4cOdK2wGLETKBW3PvgPWqT?si=x")
            .unwrap();
        let other = client.open_link("https://example.com/a?b").unwrap();

        (spotify, other)
    })
    .await
    .unwrap();

    assert_eq!(spotify, "spotify:track:4cOdK2wGLETKBW3PvgPWqT");
    assert_eq!(other, "https://example.com/a?b");
}

#[cfg(unix)]
#[tokio::test]
async fn questions_reach_the_plugin_they_name() {
    let socket = Socket::new("query");

    start(&socket.path, RecordingStore::default()).await;

    let client = client(&socket.path).await;

    let (client, idle) = send(
        client,
        Request::Query {
            plugin: "call-timer".to_owned(),
            question: "call".to_owned(),
        },
    )
    .await;
    let (_, unknown) = send(
        client,
        Request::Query {
            plugin: "nope".to_owned(),
            question: "call".to_owned(),
        },
    )
    .await;

    assert_eq!(
        idle,
        Response::Answer {
            answer: serde_json::Value::Null
        }
    );
    assert_eq!(
        unknown,
        Response::Refused {
            refusal: Refusal::UnknownPlugin {
                plugin: "nope".to_owned()
            }
        }
    );
}

#[cfg(unix)]
#[tokio::test]
async fn in_client_controls_reach_the_plugin_they_name() {
    let socket = Socket::new("controls");

    start(&socket.path, RecordingStore::default()).await;

    let client = client(&socket.path).await;
    let control = |plugin: &str, control: &str, input: serde_json::Value| Request::Control {
        plugin: plugin.to_owned(),
        control: control.to_owned(),
        input,
    };
    let file = json!({ "filename": "holiday.png", "file_size": 10, "anonymise": false });

    let (client, kept) = send(
        client,
        control("anonymise-file-names", "file", file.clone()),
    )
    .await;
    let (client, marks) = send(
        client,
        Request::Query {
            plugin: "anonymise-file-names".to_owned(),
            question: "marks".to_owned(),
        },
    )
    .await;
    let (client, unknown) = send(
        client,
        control("anonymise-file-names", "rename", file.clone()),
    )
    .await;
    let (client, invalid) = send(
        client,
        control(
            "anonymise-file-names",
            "file",
            json!({ "filename": "holiday.png" }),
        ),
    )
    .await;
    let (client, off) = send(client, control("message-logger", "file", file.clone())).await;
    let (client, nobody) = send(client, control("nope", "file", file)).await;
    let (_, bare) = tokio::task::spawn_blocking(move || {
        let mut client = client;

        let answer = client.control(
            "anonymise-file-names",
            "file",
            json!({ "filename": "b", "file_size": 1 }),
        );

        (client, answer)
    })
    .await
    .unwrap();

    assert_eq!(
        kept,
        Response::Answer {
            answer: json!({ "filename": "holiday.png", "file_size": 10, "anonymise": false })
        }
    );
    assert_eq!(
        marks,
        Response::Answer {
            answer: json!({
                "anonymise_by_default": true,
                "files": [{ "filename": "holiday.png", "file_size": 10, "anonymise": false }]
            })
        }
    );
    assert_eq!(
        unknown,
        Response::Refused {
            refusal: Refusal::UnknownControl {
                plugin: "anonymise-file-names".to_owned(),
                control: "rename".to_owned()
            }
        }
    );
    assert_eq!(
        invalid,
        Response::Refused {
            refusal: Refusal::InvalidControlInput {
                plugin: "anonymise-file-names".to_owned(),
                control: "file".to_owned()
            }
        }
    );
    assert_eq!(
        off,
        Response::Refused {
            refusal: Refusal::PluginOff {
                plugin: "message-logger".to_owned()
            }
        }
    );
    assert_eq!(
        nobody,
        Response::Refused {
            refusal: Refusal::UnknownPlugin {
                plugin: "nope".to_owned()
            }
        }
    );
    assert_eq!(bare.unwrap()["anonymise"], json!(true));
}

#[cfg(unix)]
#[tokio::test]
async fn menu_entries_come_only_from_running_plugins_and_bad_runs_are_refused() {
    let socket = Socket::new("menu");

    start(&socket.path, RecordingStore::default()).await;

    let client = client(&socket.path).await;
    let run = |plugin: &str, command: &str| Request::RunMessageCommand {
        plugin: plugin.to_owned(),
        command: command.to_owned(),
        guild: None,
        channel: 5,
        message: 9,
    };

    let (client, entries) = send(client, Request::MenuEntries { message: 9 }).await;
    let (client, off) = send(client, run("message-logger", "Edit History")).await;
    let (client, undeclared) = send(client, run("silent-typing", "Edit History")).await;
    let (_, unknown) = send(client, run("nope", "Edit History")).await;

    assert_eq!(
        entries,
        Response::Entries {
            entries: Vec::new()
        }
    );
    assert_eq!(
        off,
        Response::Refused {
            refusal: Refusal::PluginOff {
                plugin: "message-logger".to_owned()
            }
        }
    );
    assert_eq!(
        undeclared,
        Response::Refused {
            refusal: Refusal::UnknownCommand {
                plugin: "silent-typing".to_owned(),
                command: "Edit History".to_owned()
            }
        }
    );
    assert_eq!(
        unknown,
        Response::Refused {
            refusal: Refusal::UnknownPlugin {
                plugin: "nope".to_owned()
            }
        }
    );
}

#[cfg(unix)]
#[tokio::test]
async fn replaces_a_stale_socket_but_not_a_file() {
    let socket = Socket::new("stale");

    start(&socket.path, RecordingStore::default()).await;
    start(&socket.path, RecordingStore::default()).await;

    let client = client(&socket.path).await;
    let (_, response) = send(client, Request::List).await;

    let file = socket.path.with_file_name("not-a-socket");

    std::fs::write(&file, b"keep me").unwrap();

    let surface = Surface::default();
    let proxy = Proxy::bind(
        "127.0.0.1:0".parse().unwrap(),
        CertificateAuthority::ephemeral(surface.certificate_domains()).unwrap(),
        Upstream::public(Resolver::System),
        PluginHost::new(Vec::new()),
        Box::new(RecordingStore::default()),
        surface,
    )
    .await
    .unwrap();

    assert!(matches!(response, Response::Plugins { .. }));
    assert!(
        proxy
            .bind_control(&file, about(), Arc::new(NoUpdates))
            .is_err()
    );
    assert_eq!(std::fs::read(&file).unwrap(), b"keep me");
}

struct BreaksOnce {
    broken: bool,
}

static BREAKS_ONCE: PluginMeta = PluginMeta {
    id: "breaks-once",
    name: "Breaks Once",
    description: "",
    authors: &[],
    enabled_by_default: true,
    required: false,
    settings: &[],
    message_commands: &[],
    chat_commands: &[],
};

impl Plugin for BreaksOnce {
    fn meta(&self) -> &'static PluginMeta {
        &BREAKS_ONCE
    }

    fn configure(&mut self, _settings: &PluginSettings) {
        assert!(!self.broken, "cannot start");
    }
}

#[tokio::test]
async fn a_crashed_plugin_names_its_hook_and_starts_again_without_a_config_write() {
    let store = RecordingStore::default();
    let surface = Surface::default();
    let authority = CertificateAuthority::ephemeral(surface.certificate_domains()).unwrap();
    let plugins = PluginHost::new(vec![hosted(Box::new(BreaksOnce { broken: true }), true)]);

    plugins.set_rebuilder(
        |_| Some(Box::new(BreaksOnce { broken: false }) as Box<dyn Plugin>),
        |_| None,
    );

    let proxy = Proxy::bind(
        "127.0.0.1:0".parse().unwrap(),
        authority,
        Upstream::public(Resolver::System),
        plugins,
        Box::new(store.clone()),
        surface,
    )
    .await
    .unwrap();
    let control = proxy.control(about(), Arc::new(NoUpdates));

    let Response::Plugins { plugins } = control.request(Request::List) else {
        panic!("missing plugin list");
    };
    let restarted = control.request(Request::SetEnabled {
        plugin: "breaks-once".to_owned(),
        enabled: true,
    });

    assert!(plugins[0].faulted);
    assert_eq!(
        plugins[0].fault,
        Some(FaultView {
            hook: "configure".to_owned(),
            message: "cannot start".to_owned(),
            can_restart: true,
        })
    );
    assert!(matches!(
        restarted,
        Response::Changed { ref plugin, saved: Saved::ToConfig }
            if !plugin.faulted && plugin.fault.is_none()
    ));
    assert_eq!(*store.saved.lock(), []);
}
