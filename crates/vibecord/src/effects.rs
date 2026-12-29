use std::{
    collections::HashSet,
    fs, io,
    path::{Path, PathBuf},
    sync::Arc,
};

use serde_json::Value;
use tokio::sync::mpsc;
use tracing::{debug, warn};
use vibecord_plugin_api::{Effect, Notice, PluginMeta};
use vibecord_proxy::{EffectSink, PluginHost};

const STATE_EXTENSION: &str = "json";
const STAGING_EXTENSION: &str = "json.tmp";

type Queued = (&'static str, Effect);

pub struct EffectQueue(mpsc::UnboundedSender<Queued>);

impl EffectSink for EffectQueue {
    fn emit(&self, plugin: &'static PluginMeta, effect: Effect) {
        if self.0.send((plugin.id, effect)).is_err() {
            debug!(
                plugin = plugin.id,
                "the effect task has stopped; dropping a plugin effect"
            );
        }
    }
}

pub fn state_file(directory: &Path, plugin: &str) -> PathBuf {
    directory.join(plugin).with_extension(STATE_EXTENSION)
}

pub fn save(directory: &Path, plugin: &str, state: &Value) -> io::Result<()> {
    let destination = state_file(directory, plugin);
    let staging = destination.with_extension(STAGING_EXTENSION);

    fs::create_dir_all(directory)?;
    fs::write(&staging, state.to_string())?;
    fs::rename(&staging, &destination)
}

pub fn load(directory: &Path, plugin: &str) -> Option<Value> {
    let path = state_file(directory, plugin);

    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return None,

        Err(error) => {
            warn!(plugin, path = %path.display(), %error, "reading a plugin's saved state failed; it starts fresh");
            return None;
        }
    };

    serde_json::from_str(&text)
        .inspect_err(|error| {
            warn!(plugin, path = %path.display(), %error, "a plugin's saved state is not JSON; it starts fresh");
        })
        .ok()
}

pub fn restore_all(host: &PluginHost, directory: &Path) {
    for state in host.plugins() {
        if let Some(saved) = load(directory, state.meta.id) {
            let _ = host.restore(state.meta.id, &saved);
        }
    }
}

mod steam;

#[cfg(unix)]
mod desktop;
#[cfg(unix)]
use self::desktop::Notifier;

#[cfg(windows)]
mod toast;
#[cfg(windows)]
use self::toast::Notifier;
#[cfg(windows)]
pub use self::toast::{NOTICE_KEY, forget_registration};

#[cfg(unix)]
pub async fn notify(title: &str, body: &str) {
    let notice = Notice {
        title: title.to_owned(),
        body: body.to_owned(),
    };

    Notifier::default().show("vibecord", &notice).await;
}

fn coalesce(batch: Vec<Queued>) -> Vec<Queued> {
    let last_save = |plugin: &str| {
        batch
            .iter()
            .rposition(|(owner, effect)| *owner == plugin && matches!(effect, Effect::Save(_)))
    };
    let last_steam_status = batch
        .iter()
        .rposition(|(_, effect)| matches!(effect, Effect::SteamStatus(_)));

    let keep: Vec<bool> = batch
        .iter()
        .enumerate()
        .map(|(index, (plugin, effect))| match effect {
            Effect::Save(_) => last_save(plugin) == Some(index),
            Effect::SteamStatus(_) => last_steam_status == Some(index),
            _ => true,
        })
        .collect();

    batch
        .into_iter()
        .zip(keep)
        .filter_map(|(queued, kept)| kept.then_some(queued))
        .collect()
}

struct Writer {
    directory: PathBuf,
    told_unsaved: HashSet<&'static str>,
}

impl Writer {
    fn new(directory: PathBuf) -> Self {
        Self {
            directory,
            told_unsaved: HashSet::new(),
        }
    }

    async fn save(&mut self, plugin: &'static str, state: Value) -> Option<Notice> {
        let directory = self.directory.clone();
        let saved = tokio::task::spawn_blocking(move || save(&directory, plugin, &state)).await;

        let cause = match saved {
            Ok(Ok(())) => {
                debug!(plugin, "saved plugin state");
                return None;
            }

            Ok(Err(error)) => {
                warn!(plugin, %error, "saving plugin state failed");
                error.to_string()
            }

            Err(error) => {
                warn!(plugin, %error, "saving plugin state stopped");
                error.to_string()
            }
        };

        self.told_unsaved
            .insert(plugin)
            .then(|| unsaved_notice(plugin, &cause))
    }
}

fn unsaved_notice(plugin: &str, cause: &str) -> Notice {
    Notice::new(
        "Plugin data was not saved",
        format!(
            "{plugin} could not save its data, so it may be gone after Discord restarts: {cause}"
        ),
    )
}

pub fn start(directory: PathBuf) -> Arc<EffectQueue> {
    let (sender, mut receiver) = mpsc::unbounded_channel::<Queued>();

    tokio::spawn(async move {
        let mut notifier = Notifier::default();
        let mut writer = Writer::new(directory);

        while let Some(first) = receiver.recv().await {
            let mut batch = vec![first];

            while let Ok(next) = receiver.try_recv() {
                batch.push(next);
            }

            for (plugin, effect) in coalesce(batch) {
                match effect {
                    Effect::Save(state) => {
                        if let Some(notice) = writer.save(plugin, state).await {
                            notifier.show(plugin, &notice).await;
                        }
                    }

                    Effect::Notify(notice) => notifier.show(plugin, &notice).await,
                    Effect::SteamStatus(status) => steam::apply(plugin, status),

                    Effect::Fetch(_)
                    | Effect::Gateway(_)
                    | Effect::Timer { .. }
                    | Effect::Socket(_)
                    | Effect::TurnOff => {
                        debug!(
                            plugin,
                            "background fetches, gateway commands, timers, sockets and turn-offs belong to the proxy; dropping them"
                        );
                    }
                }
            }
        }
    });

    Arc::new(EffectQueue(sender))
}

#[cfg(test)]
mod tests {
    use std::time::{SystemTime, UNIX_EPOCH};

    use serde_json::json;

    use super::*;

    fn scratch() -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();

        std::env::temp_dir().join(format!("vibecord-effects-{}-{nanos}", std::process::id()))
    }

    #[test]
    fn only_the_newest_save_of_a_burst_is_written() {
        let notice = Effect::Notify(Notice::new("t", "b"));
        let batch = vec![
            ("a", Effect::Save(json!(1))),
            ("b", Effect::Save(json!(2))),
            ("a", notice.clone()),
            ("a", Effect::Save(json!(3))),
        ];

        assert_eq!(
            coalesce(batch),
            vec![
                ("b", Effect::Save(json!(2))),
                ("a", notice),
                ("a", Effect::Save(json!(3))),
            ]
        );
    }

    #[test]
    fn only_the_newest_steam_status_of_a_burst_is_run() {
        use vibecord_plugin_api::SteamStatus;

        let notice = Effect::Notify(Notice::new("t", "b"));
        let batch = vec![
            ("steam-status-sync", Effect::SteamStatus(SteamStatus::Away)),
            ("other", notice.clone()),
            ("steam-status-sync", Effect::SteamStatus(SteamStatus::Busy)),
            (
                "steam-status-sync",
                Effect::SteamStatus(SteamStatus::Online),
            ),
        ];

        assert_eq!(
            coalesce(batch),
            vec![
                ("other", notice),
                (
                    "steam-status-sync",
                    Effect::SteamStatus(SteamStatus::Online),
                ),
            ]
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_save_into_a_read_only_directory_gives_one_notice_per_plugin() {
        use std::os::unix::fs::PermissionsExt;

        let directory = scratch();

        fs::create_dir(&directory).unwrap();
        fs::set_permissions(&directory, fs::Permissions::from_mode(0o500)).unwrap();

        let mut writer = Writer::new(directory.clone());

        let first = writer.save("tags", json!(1)).await;
        let again = writer.save("tags", json!(2)).await;
        let other = writer.save("notes", json!(3)).await;

        fs::set_permissions(&directory, fs::Permissions::from_mode(0o700)).unwrap();
        fs::remove_dir_all(&directory).unwrap();

        let notice = first.unwrap();

        assert!(notice.body.starts_with("tags could not save"));
        assert!(notice.body.contains("denied"));
        assert_eq!(again, None);
        assert!(other.is_some());
    }

    #[test]
    fn saved_state_reads_back_and_bad_files_start_fresh() {
        let directory = scratch();

        assert_eq!(load(&directory, "relationship-notifier"), None);

        save(
            &directory,
            "relationship-notifier",
            &json!({ "version": 1 }),
        )
        .unwrap();

        assert_eq!(
            load(&directory, "relationship-notifier"),
            Some(json!({ "version": 1 }))
        );
        assert!(!directory.join("relationship-notifier.json.tmp").exists());

        fs::write(state_file(&directory, "broken"), "{").unwrap();

        assert_eq!(load(&directory, "broken"), None);

        fs::remove_dir_all(&directory).unwrap();
    }
}
