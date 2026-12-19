use std::{
    collections::HashMap,
    fs, io,
    path::{Path, PathBuf},
    sync::Arc,
};

use serde_json::Value;
use tokio::sync::mpsc;
use tracing::{debug, warn};
use vibecord_plugin_api::{Effect, Notice, PluginMeta};
use vibecord_proxy::{EffectSink, PluginHost};
use zbus::{Connection, Variant};

const APP_NAME: &str = "vibecord";
const NOTIFICATIONS_SERVICE: &str = "org.freedesktop.Notifications";
const NOTIFICATIONS_PATH: &str = "/org/freedesktop/Notifications";
const NOTIFY_METHOD: &str = "Notify";
const NO_REPLACED_NOTIFICATION: u32 = 0;
const SERVER_DEFAULT_TIMEOUT: i32 = -1;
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

fn load(directory: &Path, plugin: &str) -> Option<Value> {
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

#[derive(Default)]
struct Notifier {
    connection: Option<Connection>,
    unavailable: bool,
}

impl Notifier {
    async fn connection(&mut self) -> Option<&Connection> {
        if self.connection.is_none() && !self.unavailable {
            match Connection::session().await {
                Ok(connection) => self.connection = Some(connection),

                Err(error) => {
                    warn!(%error, "no session bus to show desktop notifications on; plugin notifications are dropped");
                    self.unavailable = true;
                }
            }
        }

        self.connection.as_ref()
    }

    async fn show(&mut self, plugin: &str, notice: &Notice) {
        let Some(connection) = self.connection().await else {
            return;
        };

        let hints: HashMap<&str, Variant<'_>> = HashMap::new();
        let body = (
            APP_NAME,
            NO_REPLACED_NOTIFICATION,
            "",
            notice.title.as_str(),
            notice.body.as_str(),
            Vec::<&str>::new(),
            hints,
            SERVER_DEFAULT_TIMEOUT,
        );

        if let Err(error) = connection
            .call_method(
                Some(NOTIFICATIONS_SERVICE),
                NOTIFICATIONS_PATH,
                Some(NOTIFICATIONS_SERVICE),
                NOTIFY_METHOD,
                &body,
            )
            .await
        {
            warn!(plugin, %error, "showing a desktop notification failed");
        }
    }
}

pub async fn notify(title: &str, body: &str) {
    let notice = Notice {
        title: title.to_owned(),
        body: body.to_owned(),
    };

    Notifier::default().show(APP_NAME, &notice).await;
}

fn coalesce(batch: Vec<Queued>) -> Vec<Queued> {
    let last_save = |plugin: &str| {
        batch
            .iter()
            .rposition(|(owner, effect)| *owner == plugin && matches!(effect, Effect::Save(_)))
    };
    let keep: Vec<bool> = batch
        .iter()
        .enumerate()
        .map(|(index, (plugin, effect))| {
            !matches!(effect, Effect::Save(_)) || last_save(plugin) == Some(index)
        })
        .collect();

    batch
        .into_iter()
        .zip(keep)
        .filter_map(|(queued, kept)| kept.then_some(queued))
        .collect()
}

pub fn start(directory: PathBuf) -> Arc<EffectQueue> {
    let (sender, mut receiver) = mpsc::unbounded_channel::<Queued>();

    tokio::spawn(async move {
        let mut notifier = Notifier::default();

        while let Some(first) = receiver.recv().await {
            let mut batch = vec![first];

            while let Ok(next) = receiver.try_recv() {
                batch.push(next);
            }

            for (plugin, effect) in coalesce(batch) {
                match effect {
                    Effect::Save(state) => {
                        let directory = directory.clone();
                        let saved =
                            tokio::task::spawn_blocking(move || save(&directory, plugin, &state))
                                .await;

                        match saved {
                            Ok(Ok(())) => debug!(plugin, "saved plugin state"),
                            Ok(Err(error)) => warn!(plugin, %error, "saving plugin state failed"),
                            Err(error) => warn!(plugin, %error, "saving plugin state stopped"),
                        }
                    }

                    Effect::Notify(notice) => notifier.show(plugin, &notice).await,

                    Effect::Fetch(_) | Effect::Gateway(_) | Effect::Timer { .. } => {
                        debug!(
                            plugin,
                            "background fetches, gateway commands and timers belong to the proxy; dropping them"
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
