mod window;

use std::{
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc,
        mpsc::{self, Sender},
    },
    thread,
};

use serde::Deserialize;
use serde_json::{Value, json};
use tokio::{runtime::Handle, sync::watch};
use tracing::warn;
use vibecord_control::{
    AboutView, PluginView, Request, Response, Saved,
    known::{loading_quotes, read_all},
};
use vibecord_proxy::{About, Control, Proxy, Updates};

pub use self::window::{has_window, runtime_version};
use crate::{paths::Paths, sync::ProfileReport, update};

const OPENER: &str = "explorer.exe";

pub(super) fn start(
    client: watch::Receiver<Option<u32>>,
    paths: &Paths,
    proxy: &Proxy,
    updates: Arc<dyn Updates>,
) -> Sender<()> {
    let control = proxy.control(
        About {
            inject: true,
            version: update::short_version(),
            config_file: paths.config_file.clone(),
            data_dir: paths.data_directory.clone(),
            sync: Arc::new(ProfileReport::new(&paths.data_directory)),
        },
        updates,
    );
    let runtime = Handle::current();
    let folder = paths.data_directory.join("panel");
    let (guard, stop) = mpsc::channel();

    let thread = thread::Builder::new()
        .name("vibecord-panel".into())
        .spawn(move || {
            let _entered = runtime.enter();

            if let Err(error) = window::run(&client, &folder, control, stop) {
                warn!(%error, "in-client panel unavailable, network plugins will keep running");
            }
        });

    if let Err(error) = thread {
        warn!(%error, "could not start the in-client panel");
    }

    guard
}

#[derive(Debug, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum Event {
    Ready,
    Close,
    SetEnabled {
        plugin: String,
        enabled: bool,
    },
    SetValue {
        plugin: String,
        key: String,
        value: Value,
    },
    SetInject {
        enabled: bool,
    },
    SetAutomaticUpdates {
        enabled: bool,
    },
    Update,
    ReadAll,
    OpenConfig,
    OpenData,
}

fn open_path(path: &Path) -> Option<Value> {
    let opened = Command::new(OPENER)
        .arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();

    match opened {
        Ok(_) => None,

        Err(error) => {
            warn!(%error, path = %path.display(), "opening a path from the panel failed");

            Some(json!({ "notice": format!("Could not open {}. {error}", path.display()) }))
        }
    }
}

fn open_location(control: &Control, location: fn(AboutView) -> PathBuf) -> Option<Value> {
    let Response::About { about } = control.request(Request::About) else {
        return None;
    };

    open_path(&location(about))
}

fn handle(control: &Control, event: Event) -> Option<Value> {
    let request = match event {
        Event::SetEnabled { plugin, enabled } => Request::SetEnabled { plugin, enabled },
        Event::SetValue { plugin, key, value } => Request::SetValue { plugin, key, value },
        Event::SetInject { enabled } => Request::SetInject { enabled },
        Event::SetAutomaticUpdates { enabled } => Request::SetAutomaticUpdates { enabled },
        Event::Update => Request::Update,
        Event::ReadAll => Request::Act {
            plugin: read_all::ID.into(),
            action: read_all::READ_ALL.into(),
        },
        Event::OpenConfig => return open_location(control, |about| about.config_file),
        Event::OpenData => return open_location(control, |about| about.data_dir),
        Event::Ready | Event::Close => return None,
    };

    let notice = match control.request(request) {
        Response::Changed {
            saved: Saved::ToConfig,
            ..
        } => "Saved".to_owned(),

        Response::Injected {
            about,
            saved: Saved::ToConfig,
        } => {
            return Some(json!({
                "inject": about.inject,
                "notice": "Saved. The panel setting takes effect next launch."
            }));
        }

        Response::Changed {
            saved: Saved::SessionOnly { detail },
            ..
        } => format!("Could not save this change. {detail}"),

        Response::Injected {
            saved: Saved::SessionOnly { detail },
            about,
        } => {
            return Some(json!({
                "inject": about.inject,
                "notice": format!("Could not save this change. {detail}")
            }));
        }

        Response::UpdatesSet {
            about,
            saved: Saved::ToConfig,
        } => {
            return Some(json!({ "update": update_state(&about), "notice": "Saved" }));
        }

        Response::UpdatesSet {
            saved: Saved::SessionOnly { detail },
            about,
        } => {
            return Some(json!({
                "update": update_state(&about),
                "notice": format!("Could not save this change. {detail}")
            }));
        }

        Response::About { about } => {
            return Some(json!({ "update": update_state(&about) }));
        }

        Response::Refused { refusal } => {
            return Some(json!({ "refusal": refusal }));
        }

        Response::Answer { answer } if answer["logged_in"] == true => {
            match answer["queued"].as_u64().unwrap_or_default() {
                0 => "Nothing is unread.".into(),
                1 => "Marking 1 channel as read.".into(),
                count => format!("Marking {count} channels as read."),
            }
        }

        Response::Answer { .. } => "Restart Discord with Read All enabled first.".into(),
        _ => return None,
    };

    Some(json!({ "notice": notice }))
}

fn update_state(about: &AboutView) -> Value {
    about.update.as_ref().map_or(Value::Null, |update| {
        json!({
            "automatic": update.automatic,
            "description": update.stage.description(),
            "action": update.stage.action(),
        })
    })
}

fn sync_state(about: &AboutView, now_ms: i64) -> Value {
    about
        .sync
        .as_ref()
        .map_or(Value::Null, |sync| json!(sync.description(now_ms)))
}

fn query(control: &Control, plugin: &str, question: &str) -> Value {
    match control.request(Request::Query {
        plugin: plugin.to_owned(),
        question: question.to_owned(),
    }) {
        Response::Answer { answer } => answer,
        _ => Value::Null,
    }
}

fn call_time(call: &Value, now: i64) -> Option<String> {
    let elapsed = now.saturating_sub(call["started_at"].as_i64()?).max(0) / 1000;
    let hours = elapsed / 3600;
    let minutes = elapsed / 60 % 60;

    Some(if call["seconds"].as_bool().unwrap_or(true) {
        format!("{hours}:{minutes:02}:{:02}", elapsed % 60)
    } else {
        format!("{hours} h {minutes:02} min")
    })
}

fn loading_quote(plugins: &[PluginView], seed: usize) -> Option<&str> {
    let plugin = plugins
        .iter()
        .find(|p| p.id == loading_quotes::ID && p.enabled && !p.faulted)?;
    let value = |key| {
        plugin
            .settings
            .iter()
            .find(|s| s.key == key)
            .map(|s| &s.value)
    };
    let choices = vibecord_control::quotes(
        value(loading_quotes::PRESET_QUOTES)?.as_bool()?,
        value(loading_quotes::CUSTOM_QUOTES)?.as_str()?,
    );

    choices.get(seed % choices.len().max(1)).copied()
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use vibecord_control::{SyncView, UpdateStage, UpdateView};

    use super::*;

    #[test]
    fn the_panel_is_told_the_update_stage_only_when_there_is_an_updater() {
        let mut about = AboutView {
            version: "0.3.0".into(),
            inject: true,
            config_file: PathBuf::from("config.toml"),
            data_dir: PathBuf::from("data"),
            update: None,
            sync: None,
        };

        assert_eq!(sync_state(&about, 0), Value::Null);

        about.sync = Some(SyncView {
            synced_at_ms: Some(0),
            failure: None,
        });

        assert_eq!(sync_state(&about, 60_000), json!("Synced 1 min ago"));

        assert_eq!(update_state(&about), Value::Null);

        about.update = Some(UpdateView {
            automatic: false,
            stage: UpdateStage::Current,
        });

        assert_eq!(
            update_state(&about),
            json!({
                "automatic": false,
                "description": "vibecord is up to date.",
                "action": "Check now",
            })
        );

        about.update = Some(UpdateView {
            automatic: true,
            stage: UpdateStage::Checking,
        });

        assert_eq!(update_state(&about)["action"], Value::Null);
    }

    #[test]
    fn the_panel_sends_typed_update_events() {
        let switched =
            serde_json::from_str::<Event>(r#"{"op":"set_automatic_updates","enabled":false}"#);
        let asked = serde_json::from_str::<Event>(r#"{"op":"update"}"#);

        assert!(matches!(
            switched,
            Ok(Event::SetAutomaticUpdates { enabled: false })
        ));
        assert!(matches!(asked, Ok(Event::Update)));
        assert!(serde_json::from_str::<Event>(r#"{"op":"set_automatic_updates"}"#).is_err());
    }

    #[test]
    fn the_panel_opens_paths_without_naming_them() {
        let config = serde_json::from_str::<Event>(r#"{"op":"open_config"}"#);
        let data = serde_json::from_str::<Event>(r#"{"op":"open_data"}"#);

        assert!(matches!(config, Ok(Event::OpenConfig)));
        assert!(matches!(data, Ok(Event::OpenData)));
    }

    #[test]
    fn timer_handles_both_formats_and_clock_changes() {
        let mut call = json!({ "started_at": 1000, "seconds": true });

        assert_eq!(call_time(&Value::Null, 1), None);
        assert_eq!(call_time(&call, 0).as_deref(), Some("0:00:00"));
        assert_eq!(call_time(&call, 3_724_000).as_deref(), Some("1:02:03"));

        call["seconds"] = json!(false);

        assert_eq!(call_time(&call, 3_724_000).as_deref(), Some("1 h 02 min"));
    }

    #[test]
    fn the_panel_cannot_forward_arbitrary_control_requests() {
        for input in [
            r#"{"op":"act","plugin":"read-all","action":"read_all"}"#,
            r#"{"op":"open_link","url":"https://example.com"}"#,
            r#"{"op":"run_message_command","plugin":"test","command":"x","channel":2,"message":1}"#,
            r#"{"op":"set_value","plugin":"a","key":"b","value":2,"extra":1}"#,
        ] {
            assert!(serde_json::from_str::<Event>(input).is_err());
        }
    }
}
