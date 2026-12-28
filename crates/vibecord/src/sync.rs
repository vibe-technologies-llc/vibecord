mod devices;
mod passphrase;

#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::{Path, PathBuf},
    process::Stdio,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use http::Method;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    time::{Instant, timeout, timeout_at},
};
use tracing::{info, warn};
use vibecord_control::{SyncFailureView, SyncView};
use vibecord_plugin_api::{Plugin, PluginMeta, PluginSettings, SettingValue};
use vibecord_proxy::{SettingsChange, SyncReport};
use vibecord_sync::{
    ACCOUNT_ROUTE, Contents, CryptoError, Documents, Envelope, ErrorBody, HttpError, HttpsClient,
    KdfParams, LOGIN_ROUTE, LOOPBACK_CALLBACK_PATH, SETTINGS_ROUTE, SavedDocument, Snapshot,
    StoreRequest, Stored, TOKEN_ROUTE, TokenAnswer, TokenRequest, challenge_of, changes, encode,
    is_device_id, is_loopback_host, merge, random_token, seal, sha256,
};

pub use self::{
    devices::Device,
    passphrase::{Entered, change_passphrase, enter_passphrase},
};
use self::{
    devices::ask_device_name,
    passphrase::{PendingKey, Shared, ask_existing_passphrase, ask_new_passphrase},
};
use crate::{
    config::{Config, ConfigError},
    plugins::{PluginsError, unknown_plugin},
    settings_file::{ConfigFileSettings, SaveError},
};

const PROFILE_FILE: &str = "sync.json";
const LOCK_EXTENSION: &str = "lock";
const PROFILE_VERSION: u32 = CHANGING_PASSPHRASE_PROFILE_VERSION;
const CHANGING_PASSPHRASE_PROFILE_VERSION: u32 = 3;
const RESTRICTED_PROFILE_VERSION: u32 = 2;
const UNRESTRICTED_PROFILE_VERSION: u32 = 1;
const LONGEST_REASON: usize = 240;
const NO_ANSWER: &str = "the sync server did not answer in time";
#[cfg(unix)]
const PRIVATE_FILE: u32 = 0o600;
const LOGIN_TIMEOUT: Duration = Duration::from_secs(5 * 60);
const CALLBACK_READ_TIMEOUT: Duration = Duration::from_secs(10);
const CALLBACK_LIMIT: usize = 8 * 1024;
const LAUNCH_TIMEOUT: Duration = Duration::from_secs(5);
const SESSION_CHECK: Duration = Duration::from_secs(30);
const EXIT_TIMEOUT: Duration = Duration::from_secs(5);
const CONFLICT_ATTEMPTS: usize = 3;
const PASSPHRASE_ATTEMPTS: usize = 3;
const SHORTEST_PASSPHRASE: usize = 12;
const ENABLED_KEY: &str = "enabled";

#[derive(Debug, thiserror::Error)]
pub enum SyncError {
    #[error("settings sync is not set up; run `vibecord sync login <server>` first")]
    NotLoggedIn,
    #[error("reading the sync profile {path} failed")]
    ProfileRead {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("the sync profile {path} is not one vibecord wrote")]
    ProfileCorrupt {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },
    #[error("the sync profile {path} is at version {found}, newer than this vibecord reads")]
    ProfileVersion { path: PathBuf, found: u32 },
    #[error("locking the sync profile through {path} failed")]
    ProfileLock {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("writing the sync profile {path} failed")]
    ProfileWrite {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("`{url}` is not an https address (plain http only for this machine)")]
    InvalidServer { url: String },
    #[error(transparent)]
    Http(#[from] HttpError),
    #[error(transparent)]
    Crypto(#[from] CryptoError),
    #[error("the sync server refused the {step} with HTTP {status} ({reason})")]
    Refused {
        step: &'static str,
        status: u16,
        reason: String,
    },
    #[error(
        "the sync server no longer accepts this device's token; run `vibecord sync login` again"
    )]
    SignedOut,
    #[error("the sync server's answer to the {step} could not be read")]
    Unreadable { step: &'static str },
    #[error(
        "the sync server returned settings older than this device last saw (generation {found}, expected at least {known}); nothing was changed"
    )]
    Rollback { found: u64, known: u64 },
    #[error("another device kept saving at the same moment; try `vibecord sync now` again")]
    KeptConflicting,
    #[error(transparent)]
    Config(#[from] ConfigError),
    #[error(transparent)]
    Save(#[from] SaveError),
    #[error("waiting for the browser's sign-in on this machine failed")]
    Listener(#[source] io::Error),
    #[error("the sign-in in the browser did not finish within {minutes} minutes")]
    LoginTimedOut { minutes: u64 },
    #[error("reading the passphrase failed")]
    Passphrase(#[source] io::Error),
    #[error("the passphrase needs at least {SHORTEST_PASSPHRASE} characters")]
    PassphraseTooShort,
    #[error("the two passphrases differ")]
    PassphrasesDiffer,
    #[error("the passphrase does not open the settings stored for this account")]
    WrongPassphrase,
    #[error("that is the passphrase already in use")]
    PassphraseUnchanged,
    #[error(
        "the sync passphrase was changed on another device; run `vibecord sync passphrase --enter` and type the new one"
    )]
    PassphraseChanged,
    #[error(
        "the sync server returned settings sealed with a passphrase that has been replaced; nothing was changed. If the server was restored from a backup, run `vibecord sync login` again"
    )]
    RetiredPassphrase,
    #[error(
        "the server did not confirm the new passphrase, so either may be in use; this device keeps both, and `vibecord sync passphrase` finds out which one is current"
    )]
    PassphraseUnconfirmed(#[source] HttpError),
    #[error(
        "the sync server is too old to list or sign out single devices; update vibecord-server"
    )]
    ServerTooOld,
    #[error("this account has no device with that id; `vibecord sync devices` lists them")]
    UnknownDevice,
    #[error("that is this device; run `vibecord sync logout` to sign it out")]
    OwnDevice,
    #[error(transparent)]
    Plugin(#[from] PluginsError),
    #[error("writing the synced saved state of {plugin} failed")]
    DocumentWrite {
        plugin: String,
        #[source]
        source: io::Error,
    },
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
struct Profile {
    version: u32,
    server: String,
    user_id: String,
    token: String,
    key: String,
    kdf: KdfParams,
    base: Snapshot,
    #[serde(default)]
    documents_base: BTreeMap<String, String>,
    revision: u64,
    generation: u64,
    synced_at_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_failure: Option<Failure>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    excluded: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    rejoining: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    device_id: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pending: Vec<PendingKey>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    retired_salts: BTreeSet<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct Failure {
    pub reason: String,
    pub at_ms: i64,
}

impl Profile {
    fn needed_version(&self) -> u32 {
        if !self.pending.is_empty() {
            CHANGING_PASSPHRASE_PROFILE_VERSION
        } else if self.excluded.is_empty() && self.rejoining.is_empty() {
            UNRESTRICTED_PROFILE_VERSION
        } else {
            RESTRICTED_PROFILE_VERSION
        }
    }

    fn forget(&mut self, plugin: &str) {
        self.base.remove(plugin);
        self.documents_base.remove(plugin);
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Outcome {
    pub documents: usize,
    pub written: usize,
    pub skipped: usize,
    pub pushed: bool,
}

#[derive(Debug, PartialEq)]
enum Write {
    Enabled(bool),
    Value(SettingValue),
}

pub fn plugin_lists(plugins: &[Box<dyn Plugin>]) -> (Vec<&'static PluginMeta>, Vec<&'static str>) {
    (
        plugins.iter().map(|plugin| plugin.meta()).collect(),
        plugins
            .iter()
            .filter(|plugin| plugin.syncs_saved_state())
            .map(|plugin| plugin.meta().id)
            .collect(),
    )
}

pub fn profile_path(data_directory: &Path) -> PathBuf {
    data_directory.join(PROFILE_FILE)
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| {
            i64::try_from(elapsed.as_millis()).unwrap_or(i64::MAX)
        })
}

fn lock_profile(path: &Path) -> Result<fs::File, SyncError> {
    let lock = path.with_extension(LOCK_EXTENSION);
    let failed = |source| SyncError::ProfileLock {
        path: lock.clone(),
        source,
    };

    if let Some(directory) = lock.parent() {
        fs::create_dir_all(directory).map_err(failed)?;
    }

    let mut options = fs::OpenOptions::new();

    #[cfg(unix)]
    options.mode(PRIVATE_FILE);

    let file = options
        .write(true)
        .create(true)
        .truncate(false)
        .open(&lock)
        .map_err(failed)?;

    match file.lock() {
        Err(error) if error.kind() != io::ErrorKind::Unsupported => Err(failed(error)),
        _ => Ok(file),
    }
}

fn load_profile(path: &Path) -> Result<Option<Profile>, SyncError> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),

        Err(source) => {
            return Err(SyncError::ProfileRead {
                path: path.to_owned(),
                source,
            });
        }
    };
    let profile: Profile =
        serde_json::from_slice(&bytes).map_err(|source| SyncError::ProfileCorrupt {
            path: path.to_owned(),
            source,
        })?;

    if profile.version > PROFILE_VERSION {
        return Err(SyncError::ProfileVersion {
            path: path.to_owned(),
            found: profile.version,
        });
    }

    Ok(Some(profile))
}

fn save_profile(path: &Path, profile: &Profile) -> Result<(), SyncError> {
    let failed = |source| SyncError::ProfileWrite {
        path: path.to_owned(),
        source,
    };
    let partial = path.with_extension("json.partial");
    let stamped = Profile {
        version: profile.needed_version(),
        ..profile.clone()
    };
    let bytes = serde_json::to_vec_pretty(&stamped).unwrap_or_default();

    if let Some(directory) = path.parent() {
        fs::create_dir_all(directory).map_err(failed)?;
    }

    let mut options = fs::OpenOptions::new();

    #[cfg(unix)]
    options.mode(PRIVATE_FILE);

    options
        .write(true)
        .create(true)
        .truncate(true)
        .open(&partial)
        .and_then(|mut file| io::Write::write_all(&mut file, &bytes).and_then(|()| file.sync_all()))
        .map_err(failed)?;

    fs::rename(&partial, path).map_err(failed)?;

    #[cfg(unix)]
    if let Some(directory) = path.parent() {
        fs::File::open(directory)
            .and_then(|directory| directory.sync_all())
            .map_err(failed)?;
    }

    Ok(())
}

pub fn server_url(text: &str) -> Result<String, SyncError> {
    let trimmed = text.trim().trim_end_matches('/');
    let invalid = || SyncError::InvalidServer {
        url: text.to_owned(),
    };

    let uri: http::Uri = trimmed.parse().map_err(|_| invalid())?;
    let host = uri.host().ok_or_else(invalid)?;

    match uri.scheme_str() {
        Some("https") => Ok(trimmed.to_owned()),
        Some("http") if is_loopback_host(host) => Ok(trimmed.to_owned()),
        _ => Err(invalid()),
    }
}

fn applicable(
    metas: &[&'static PluginMeta],
    plugin: &str,
    key: &str,
    value: &Value,
) -> Option<Write> {
    let meta = metas.iter().find(|meta| meta.id == plugin)?;

    if key == ENABLED_KEY {
        return value
            .as_bool()
            .filter(|enabled| *enabled || !meta.required)
            .map(Write::Enabled);
    }

    PluginSettings::defaults(meta.settings)
        .update(key, value)
        .ok()
        .map(Write::Value)
}

fn file_snapshot(config: &Config) -> Snapshot {
    config
        .plugins
        .iter()
        .map(|(plugin, table)| {
            let values = table
                .iter()
                .filter_map(|(key, value)| {
                    serde_json::to_value(value)
                        .ok()
                        .map(|value| (key.clone(), value))
                })
                .collect();

            (plugin.clone(), values)
        })
        .collect()
}

fn local_view(file: &Snapshot, base: &Snapshot, metas: &[&'static PluginMeta]) -> Snapshot {
    let mut view = file.clone();

    for (plugin, values) in base {
        for (key, value) in values {
            let in_file = file
                .get(plugin)
                .is_some_and(|table| table.contains_key(key));

            if !in_file && applicable(metas, plugin, key, value).is_none() {
                view.entry(plugin.clone())
                    .or_default()
                    .insert(key.clone(), value.clone());
            }
        }
    }

    view
}

fn apply(
    settings: &ConfigFileSettings,
    metas: &[&'static PluginMeta],
    file: &Snapshot,
    local: &Snapshot,
    merged: &Snapshot,
) -> Result<(usize, usize), SyncError> {
    let mut written = 0;
    let mut skipped = 0;

    for change in changes(local, merged) {
        match &change.value {
            Some(value) => match applicable(metas, &change.plugin, &change.key, value) {
                Some(Write::Enabled(enabled)) => {
                    settings.apply(SettingsChange::Enabled {
                        plugin: &change.plugin,
                        enabled,
                    })?;
                    written += 1;
                }

                Some(Write::Value(value)) => {
                    settings.apply(SettingsChange::Value {
                        plugin: &change.plugin,
                        key: &change.key,
                        value: &value,
                    })?;
                    written += 1;
                }

                None => skipped += 1,
            },

            None if file
                .get(&change.plugin)
                .is_some_and(|table| table.contains_key(&change.key)) =>
            {
                settings.remove(&change.plugin, &change.key)?;
                written += 1;
            }

            None => {}
        }
    }

    Ok((written, skipped))
}

fn without<T>(
    mut entries: BTreeMap<String, T>,
    excluded: &BTreeSet<String>,
) -> BTreeMap<String, T> {
    entries.retain(|plugin, _| !excluded.contains(plugin));
    entries
}

fn only<T: Clone>(
    entries: &BTreeMap<String, T>,
    plugins: &BTreeSet<String>,
) -> BTreeMap<String, T> {
    entries
        .iter()
        .filter(|(plugin, _)| plugins.contains(*plugin))
        .map(|(plugin, entry)| (plugin.clone(), entry.clone()))
        .collect()
}

fn rejoin_base(
    mut base: Snapshot,
    local: &Snapshot,
    shared: &Snapshot,
    rejoining: &BTreeSet<String>,
) -> Snapshot {
    for plugin in rejoining {
        base.remove(plugin);

        let (Some(ours), Some(theirs)) = (local.get(plugin), shared.get(plugin)) else {
            continue;
        };

        let clashing = ours
            .iter()
            .filter(|(key, _)| theirs.contains_key(*key))
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect();

        base.insert(plugin.clone(), clashing);
    }

    base
}

fn rejoin_documents_base(
    mut base: BTreeMap<String, String>,
    local: &Documents,
    shared: &Documents,
    rejoining: &BTreeSet<String>,
) -> BTreeMap<String, String> {
    for plugin in rejoining {
        if shared.contains_key(plugin)
            && let Some(ours) = local.get(plugin)
        {
            base.insert(plugin.clone(), document_hash(&ours.document));
        }
    }

    base
}

fn failure_reason(error: &SyncError, profile: &Profile) -> String {
    let described = match error {
        SyncError::Refused { step, status, .. } => {
            format!("the sync server refused the {step} with HTTP {status}")
        }

        SyncError::Config(_) | SyncError::Save(_) => {
            "the config file could not be read or written; `vibecord plugins` shows why".to_owned()
        }

        SyncError::Crypto(error) => error.to_string(),
        other => crate::launch::report_chain(other),
    };
    let scrubbed = [&profile.token, &profile.key, &profile.user_id]
        .into_iter()
        .chain(profile.pending.iter().map(|pending| &pending.key))
        .filter(|secret| !secret.is_empty())
        .fold(described, |text, secret| text.replace(secret.as_str(), "…"));

    scrubbed.chars().take(LONGEST_REASON).collect()
}

pub struct ProfileReport {
    path: PathBuf,
}

impl ProfileReport {
    pub fn new(data_directory: &Path) -> Self {
        Self {
            path: profile_path(data_directory),
        }
    }
}

impl std::fmt::Debug for ProfileReport {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("ProfileReport")
    }
}

impl SyncReport for ProfileReport {
    fn view(&self) -> Option<SyncView> {
        let profile = load_profile(&self.path).ok()??;

        Some(SyncView {
            synced_at_ms: (profile.synced_at_ms != 0).then_some(profile.synced_at_ms),
            failure: profile.last_failure.map(|failure| SyncFailureView {
                reason: failure.reason,
                at_ms: failure.at_ms,
            }),
        })
    }
}

fn refusal(step: &'static str, answer: &vibecord_sync::Incoming) -> SyncError {
    if answer.status == 401 {
        return SyncError::SignedOut;
    }

    SyncError::Refused {
        step,
        status: answer.status,
        reason: answer.json::<ErrorBody>().map_or_else(
            || String::from_utf8_lossy(&answer.body).into_owned(),
            |body| body.error,
        ),
    }
}

async fn fetch(client: &HttpsClient, profile: &Profile) -> Result<Stored, SyncError> {
    let answer = client
        .send(
            vibecord_sync::Outgoing::new(
                Method::GET,
                format!("{}{SETTINGS_ROUTE}", profile.server),
            )
            .bearer(&profile.token),
        )
        .await?;

    if !answer.is_success() {
        return Err(refusal("settings read", &answer));
    }

    answer.json().ok_or(SyncError::Unreadable {
        step: "settings read",
    })
}

pub struct Syncer {
    profile_path: PathBuf,
    config_path: PathBuf,
    state_directory: PathBuf,
    settings: ConfigFileSettings,
    metas: Vec<&'static PluginMeta>,
    documents: Vec<&'static str>,
    client: HttpsClient,
}

struct DocumentMerge {
    merged: Documents,
    base: BTreeMap<String, String>,
    unsent_base: BTreeMap<String, String>,
    write: Vec<(String, Value)>,
}

fn document_hash(document: &Value) -> String {
    encode(&sha256(&serde_json::to_vec(document).unwrap_or_default()))
}

fn modified_ms(path: &Path) -> i64 {
    fs::metadata(path)
        .and_then(|metadata| metadata.modified())
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |elapsed| {
            i64::try_from(elapsed.as_millis()).unwrap_or(i64::MAX)
        })
}

fn local_documents(directory: &Path, plugins: &[&'static str]) -> Documents {
    plugins
        .iter()
        .filter_map(|plugin| {
            let path = crate::effects::state_file(directory, plugin);
            let document = serde_json::from_slice(&fs::read(&path).ok()?).ok()?;

            Some((
                (*plugin).to_owned(),
                SavedDocument {
                    written_at_ms: modified_ms(&path),
                    document,
                },
            ))
        })
        .collect()
}

fn merge_documents(
    base: &BTreeMap<String, String>,
    local: &Documents,
    remote: &Documents,
    may_write: bool,
) -> DocumentMerge {
    let mut merge = DocumentMerge {
        merged: Documents::new(),
        base: BTreeMap::new(),
        unsent_base: BTreeMap::new(),
        write: Vec::new(),
    };
    let plugins: BTreeSet<&String> = local.keys().chain(remote.keys()).collect();

    for plugin in plugins {
        let ours = local.get(plugin);
        let theirs = remote.get(plugin);
        let before = base.get(plugin);
        let our_hash = ours.map(|saved| document_hash(&saved.document));
        let their_hash = theirs.map(|saved| document_hash(&saved.document));

        let ours_changed = our_hash.is_some() && our_hash.as_ref() != before;
        let theirs_changed = their_hash.is_some() && their_hash.as_ref() != before;

        let take_theirs = match (ours, theirs) {
            (_, None) => false,
            (None, Some(_)) => true,

            (Some(ours), Some(theirs)) => {
                theirs_changed
                    && (!ours_changed
                        || our_hash == their_hash
                        || theirs.written_at_ms > ours.written_at_ms)
            }
        };

        match (take_theirs, ours, theirs) {
            (true, _, Some(theirs)) => {
                let held = our_hash != their_hash && !may_write;
                let agreed = if held {
                    before.cloned()
                } else {
                    their_hash.clone()
                };

                merge.merged.insert(plugin.clone(), theirs.clone());

                if let Some(agreed) = agreed {
                    merge.base.insert(plugin.clone(), agreed.clone());
                    merge.unsent_base.insert(plugin.clone(), agreed);
                }

                if our_hash != their_hash && may_write {
                    merge.write.push((plugin.clone(), theirs.document.clone()));
                }
            }

            (_, Some(ours), _) => {
                merge.merged.insert(plugin.clone(), ours.clone());
                merge
                    .base
                    .insert(plugin.clone(), our_hash.unwrap_or_default());

                if let Some(agreed) = their_hash.or_else(|| before.cloned()) {
                    merge.unsent_base.insert(plugin.clone(), agreed);
                }
            }

            _ => {}
        }
    }

    merge
}

impl Syncer {
    pub fn new(
        data_directory: &Path,
        config_path: &Path,
        state_directory: &Path,
        settings: ConfigFileSettings,
        metas: Vec<&'static PluginMeta>,
        documents: Vec<&'static str>,
    ) -> Result<Self, SyncError> {
        Ok(Self {
            profile_path: profile_path(data_directory),
            config_path: config_path.to_owned(),
            state_directory: state_directory.to_owned(),
            settings,
            metas,
            documents,
            client: HttpsClient::new()?,
        })
    }

    pub fn is_set_up(&self) -> bool {
        self.profile_path.is_file()
    }

    fn local_differs(&self) -> Result<bool, SyncError> {
        let Some(profile) = load_profile(&self.profile_path)? else {
            return Ok(false);
        };
        let excluded = &profile.excluded;
        let file = without(file_snapshot(&Config::load(&self.config_path)?), excluded);

        let base = without(profile.base.clone(), excluded);
        let documents_changed = without(
            local_documents(&self.state_directory, &self.documents),
            excluded,
        )
        .iter()
        .any(|(plugin, saved)| {
            profile.documents_base.get(plugin) != Some(&document_hash(&saved.document))
        });

        Ok(documents_changed || local_view(&file, &base, &self.metas) != base)
    }

    fn record_failure(&self, describe: impl FnOnce(&Profile) -> String) {
        let Ok(_lock) = lock_profile(&self.profile_path) else {
            return;
        };
        let Ok(Some(mut profile)) = load_profile(&self.profile_path) else {
            return;
        };

        profile.last_failure = Some(Failure {
            reason: describe(&profile),
            at_ms: now_ms(),
        });

        if let Err(error) = save_profile(&self.profile_path, &profile) {
            warn!(error = %crate::launch::report_chain(&error), "recording the sync failure failed");
        }
    }

    fn record_error(&self, error: &SyncError) {
        self.record_failure(|profile| failure_reason(error, profile));
    }

    fn save_synced(&self, synced: Profile, rejoined: &BTreeSet<String>) -> Result<(), SyncError> {
        let _lock = lock_profile(&self.profile_path)?;
        let Some(current) =
            load_profile(&self.profile_path)?.filter(|current| current.token == synced.token)
        else {
            return Ok(());
        };
        let mut profile = Profile {
            base: synced.base,
            documents_base: synced.documents_base,
            revision: synced.revision.max(current.revision),
            generation: synced.generation.max(current.generation),
            synced_at_ms: synced.synced_at_ms,
            last_failure: synced.last_failure,
            rejoining: current.rejoining.difference(rejoined).cloned().collect(),
            ..current
        };

        for plugin in profile.excluded.clone() {
            profile.forget(&plugin);
        }

        save_profile(&self.profile_path, &profile)
    }

    async fn store_envelope(
        &self,
        profile: &Profile,
        if_revision: u64,
        envelope: Envelope,
    ) -> Result<vibecord_sync::Incoming, HttpError> {
        self.client
            .send(
                vibecord_sync::Outgoing::new(
                    Method::PUT,
                    format!("{}{SETTINGS_ROUTE}", profile.server),
                )
                .bearer(&profile.token)
                .json(&StoreRequest {
                    if_revision,
                    envelope,
                }),
            )
            .await
    }

    pub fn exclude(&self, plugin: &str) -> Result<bool, SyncError> {
        let _lock = lock_profile(&self.profile_path)?;
        let mut profile = self.profile_naming(plugin)?;

        let added = profile.excluded.insert(plugin.to_owned());

        profile.rejoining.remove(plugin);
        profile.forget(plugin);
        save_profile(&self.profile_path, &profile)?;

        Ok(added)
    }

    pub fn include(&self, plugin: &str) -> Result<bool, SyncError> {
        let _lock = lock_profile(&self.profile_path)?;
        let mut profile = self.profile_naming(plugin)?;

        let removed = profile.excluded.remove(plugin);

        if removed {
            profile.rejoining.insert(plugin.to_owned());
            save_profile(&self.profile_path, &profile)?;
        }

        Ok(removed)
    }

    fn profile_naming(&self, plugin: &str) -> Result<Profile, SyncError> {
        let profile = load_profile(&self.profile_path)?.ok_or(SyncError::NotLoggedIn)?;

        if !self.metas.iter().any(|meta| meta.id == plugin) {
            return Err(unknown_plugin(plugin, self.metas.iter().map(|meta| meta.id)).into());
        }

        Ok(profile)
    }

    pub async fn sync(&self, may_write_documents: bool) -> Result<Outcome, SyncError> {
        let finished = self.exchange(may_write_documents).await;

        if let Err(error) = &finished {
            self.record_error(error);
        }

        finished
    }

    async fn exchange(&self, may_write_documents: bool) -> Result<Outcome, SyncError> {
        let mut outcome = Outcome::default();

        for _ in 0..CONFLICT_ATTEMPTS {
            let Shared {
                mut profile,
                key,
                revision: read_revision,
                is_empty,
                contents: remote,
            } = self.read_shared().await?;
            let excluded = profile.excluded.clone();
            let rejoining = profile.rejoining.clone();

            let file = without(file_snapshot(&Config::load(&self.config_path)?), &excluded);
            let base = without(profile.base.clone(), &excluded);
            let shared = without(remote.plugins.clone(), &excluded);

            let local = local_view(&file, &base, &self.metas);
            let base = rejoin_base(base, &local, &shared, &rejoining);

            let merged = merge(&base, &local, &shared);

            let (written, skipped) = apply(&self.settings, &self.metas, &file, &local, &merged)?;
            let ours = without(
                local_documents(&self.state_directory, &self.documents),
                &excluded,
            );
            let theirs = without(remote.documents.clone(), &excluded);

            let documents_base = rejoin_documents_base(
                without(profile.documents_base.clone(), &excluded),
                &ours,
                &theirs,
                &rejoining,
            );
            let documents = merge_documents(&documents_base, &ours, &theirs, may_write_documents);
            let mut sent = only(&remote.plugins, &excluded);
            let mut sent_documents = only(&remote.documents, &excluded);

            sent.extend(merged.clone());
            sent_documents.extend(documents.merged.clone());

            for (plugin, document) in &documents.write {
                crate::effects::save(&self.state_directory, plugin, document).map_err(
                    |source| SyncError::DocumentWrite {
                        plugin: plugin.clone(),
                        source,
                    },
                )?;
            }

            outcome.written += written;
            outcome.documents += documents.write.len();
            outcome.skipped = skipped;

            let mut generation = remote.generation;
            let mut revision = read_revision;

            if sent != remote.plugins || sent_documents != remote.documents || is_empty {
                generation = remote.generation.max(profile.generation) + 1;

                let sealed = seal(
                    &key,
                    &profile.kdf,
                    &profile.user_id,
                    &Contents {
                        generation,
                        written_at_ms: now_ms(),
                        plugins: sent,
                        documents: sent_documents,
                    },
                )?;
                let answer = self.store_envelope(&profile, read_revision, sealed).await?;

                if answer.status == 409 {
                    profile.base = shared;
                    profile.documents_base = documents.unsent_base;
                    self.save_synced(profile, &BTreeSet::new())?;
                    continue;
                }

                if !answer.is_success() {
                    return Err(refusal("settings save", &answer));
                }

                revision = answer
                    .json::<Stored>()
                    .ok_or(SyncError::Unreadable {
                        step: "settings save",
                    })?
                    .revision;
                outcome.pushed = true;
            }

            profile.base = merged;
            profile.documents_base = documents.base;
            profile.revision = revision;
            profile.generation = generation;
            profile.synced_at_ms = now_ms();
            profile.last_failure = None;
            self.save_synced(profile, &rejoining)?;

            return Ok(outcome);
        }

        Err(SyncError::KeptConflicting)
    }

    pub async fn at_launch(&self) -> bool {
        if !self.is_set_up() {
            return false;
        }

        match timeout(LAUNCH_TIMEOUT, self.sync(true)).await {
            Ok(Ok(outcome)) => {
                info!(
                    written = outcome.written,
                    pushed = outcome.pushed,
                    skipped = outcome.skipped,
                    "settings synced"
                );
                outcome.written > 0
            }

            Ok(Err(error)) => {
                warn!(error = %crate::launch::report_chain(&error), "syncing settings failed; launching with the local ones");
                false
            }

            Err(_) => {
                self.record_failure(|_| NO_ANSWER.to_owned());
                warn!(
                    seconds = LAUNCH_TIMEOUT.as_secs(),
                    "the sync server did not answer in time; launching with the local settings"
                );
                false
            }
        }
    }

    async fn push_if_changed(&self, may_write_documents: bool) {
        match self.local_differs() {
            Ok(false) => {}
            Ok(true) => match self.sync(may_write_documents).await {
                Ok(outcome) => info!(
                    written = outcome.written,
                    pushed = outcome.pushed,
                    "settings synced after a change"
                ),

                Err(error) => {
                    warn!(error = %crate::launch::report_chain(&error), "syncing a settings change failed; trying again later");
                }
            },

            Err(error) => {
                self.record_error(&error);
                warn!(error = %crate::launch::report_chain(&error), "reading the settings to sync failed");
            }
        }
    }

    pub async fn watch(self: std::sync::Arc<Self>) {
        let mut ticks = tokio::time::interval(SESSION_CHECK);

        ticks.tick().await;

        while self.is_set_up() {
            ticks.tick().await;
            self.push_if_changed(false).await;
        }
    }

    pub async fn at_exit(&self) {
        if self.is_set_up()
            && timeout(EXIT_TIMEOUT, self.push_if_changed(false))
                .await
                .is_err()
        {
            self.record_failure(|_| NO_ANSWER.to_owned());
            warn!("the sync server did not answer in time; the change goes out at the next launch");
        }
    }
}

fn query_value<'a>(query: &'a str, name: &str) -> Option<&'a str> {
    query
        .split('&')
        .filter_map(|pair| pair.split_once('='))
        .find_map(|(key, value)| (key == name).then_some(value))
}

async fn answer_browser(stream: &mut TcpStream, status: &str, text: &str) {
    let response = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n{text}",
        text.len()
    );
    let _ = stream.write_all(response.as_bytes()).await;
}

async fn read_request_line(stream: &mut TcpStream) -> Option<String> {
    let mut buffer = Vec::new();
    let mut chunk = [0; 1024];

    while !buffer.windows(4).any(|window| window == b"\r\n\r\n") && buffer.len() < CALLBACK_LIMIT {
        let read = timeout(CALLBACK_READ_TIMEOUT, stream.read(&mut chunk))
            .await
            .ok()?
            .ok()?;

        if read == 0 {
            break;
        }

        buffer.extend_from_slice(&chunk[..read]);
    }

    let text = String::from_utf8_lossy(&buffer);

    text.lines().next().map(str::to_owned)
}

fn callback_code(request_line: &str, state: &str) -> Option<Result<String, String>> {
    let target = request_line.strip_prefix("GET ")?.split(' ').next()?;
    let query = target
        .strip_prefix(LOOPBACK_CALLBACK_PATH)?
        .strip_prefix('?')?;

    if query_value(query, "state") != Some(state) {
        return Some(Err("state".to_owned()));
    }

    Some(
        query_value(query, "code")
            .map(str::to_owned)
            .ok_or_else(|| "code".to_owned()),
    )
}

async fn wait_for_code(listener: TcpListener, state: &str) -> Result<String, SyncError> {
    let deadline = Instant::now() + LOGIN_TIMEOUT;

    loop {
        let (mut stream, _) = timeout_at(deadline, listener.accept())
            .await
            .map_err(|_| SyncError::LoginTimedOut {
                minutes: LOGIN_TIMEOUT.as_secs() / 60,
            })?
            .map_err(SyncError::Listener)?;
        let Some(line) = read_request_line(&mut stream).await else {
            continue;
        };

        match callback_code(&line, state) {
            Some(Ok(code)) => {
                answer_browser(
                    &mut stream,
                    "200 OK",
                    "vibecord is signed in to settings sync. You can close this tab and return to the terminal.",
                )
                .await;
                return Ok(code);
            }

            Some(Err(_)) => {
                answer_browser(
                    &mut stream,
                    "400 Bad Request",
                    "This sign-in does not belong to the vibecord waiting on this machine.",
                )
                .await;
            }

            None => answer_browser(&mut stream, "404 Not Found", "").await,
        }
    }
}

fn open_in_browser(url: &str) {
    #[cfg(unix)]
    let opener = "xdg-open";
    #[cfg(windows)]
    let opener = "explorer.exe";

    let opened = std::process::Command::new(opener)
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();

    if opened.is_err() {
        println!("Open the address above in a browser to continue.");
    }
}

pub async fn login(
    syncer: &Syncer,
    server: &str,
    may_write_documents: bool,
) -> Result<(String, Outcome), SyncError> {
    let server = server_url(server)?;
    let listener = TcpListener::bind(("127.0.0.1", 0))
        .await
        .map_err(SyncError::Listener)?;
    let port = listener.local_addr().map_err(SyncError::Listener)?.port();
    let state = random_token().map_err(CryptoError::from)?;
    let verifier = random_token().map_err(CryptoError::from)?;
    let url = format!(
        "{server}{LOGIN_ROUTE}?port={port}&state={state}&challenge={}",
        challenge_of(&verifier)
    );

    println!("Sign in with Discord to {server}:\n\n  {url}\n");
    open_in_browser(&url);

    let code = wait_for_code(listener, &state).await?;
    let answer = syncer
        .client
        .send(
            vibecord_sync::Outgoing::new(Method::POST, format!("{server}{TOKEN_ROUTE}"))
                .json(&TokenRequest { code, verifier }),
        )
        .await?;

    if !answer.is_success() {
        return Err(refusal("sign-in", &answer));
    }

    let signed: TokenAnswer = answer
        .json()
        .ok_or(SyncError::Unreadable { step: "sign-in" })?;
    let excluded = load_profile(&syncer.profile_path)
        .ok()
        .flatten()
        .map(|previous| previous.excluded)
        .unwrap_or_default();

    let mut profile = Profile {
        version: UNRESTRICTED_PROFILE_VERSION,
        server,
        user_id: signed.user_id.clone(),
        token: signed.token,
        key: String::new(),
        kdf: KdfParams::fresh()?,
        base: Snapshot::new(),
        documents_base: BTreeMap::new(),
        revision: 0,
        generation: 0,
        synced_at_ms: 0,
        last_failure: None,
        excluded,
        rejoining: BTreeSet::new(),
        device_id: signed.device.filter(|device| is_device_id(device)),
        pending: Vec::new(),
        retired_salts: BTreeSet::new(),
    };

    let stored = fetch(&syncer.client, &profile).await?;

    let key = match &stored.envelope {
        Some(envelope) => {
            profile.kdf = envelope.kdf.clone();
            ask_existing_passphrase(&profile.user_id, envelope)?
        }

        None => {
            let passphrase = ask_new_passphrase()?;

            println!("Deriving the key…");
            profile.kdf.derive(&passphrase)?
        }
    };

    profile.key = key.encoded();

    {
        let _lock = lock_profile(&syncer.profile_path)?;

        save_profile(&syncer.profile_path, &profile)?;
    }

    if let Some(device) = &profile.device_id
        && let Some(name) = ask_device_name()
        && let Err(error) = syncer.name_device(&profile, &key, device, &name).await
    {
        println!("The name was not saved, so this device shows as unnamed: {error}.");
    }

    let outcome = syncer.sync(may_write_documents).await?;

    Ok((signed.user_id, outcome))
}

#[derive(Debug, PartialEq, Eq)]
pub enum LogoutOutcome {
    Forgotten,
    Revoked,
    TokenLeft { device: Option<String> },
}

pub struct Status {
    pub device: Option<String>,
    pub server: String,
    pub user_id: String,
    pub revision: u64,
    pub generation: u64,
    pub synced_at_ms: i64,
    pub plugins: usize,
    pub pending: bool,
    pub failure: Option<Failure>,
    pub excluded: Vec<String>,
}

pub fn status(syncer: &Syncer) -> Result<Status, SyncError> {
    let profile = load_profile(&syncer.profile_path)?.ok_or(SyncError::NotLoggedIn)?;

    Ok(Status {
        pending: syncer.local_differs()?,
        device: profile.device_id,
        server: profile.server,
        user_id: profile.user_id,
        revision: profile.revision,
        generation: profile.generation,
        synced_at_ms: profile.synced_at_ms,
        plugins: profile.base.len(),
        failure: profile.last_failure,
        excluded: profile.excluded.into_iter().collect(),
    })
}

pub async fn logout(syncer: &Syncer, forget: bool) -> Result<LogoutOutcome, SyncError> {
    let profile = load_profile(&syncer.profile_path)?.ok_or(SyncError::NotLoggedIn)?;
    let route = if forget { ACCOUNT_ROUTE } else { TOKEN_ROUTE };
    let answer = syncer
        .client
        .send(
            vibecord_sync::Outgoing::new(Method::DELETE, format!("{}{route}", profile.server))
                .bearer(&profile.token),
        )
        .await;
    let reached = match answer {
        Ok(answer) if answer.is_success() || answer.status == 401 => true,
        Ok(answer) if forget => return Err(refusal("account removal", &answer)),
        Ok(_) => false,
        Err(error) if forget => return Err(error.into()),
        Err(_) => false,
    };

    let _lock = lock_profile(&syncer.profile_path)?;

    match fs::remove_file(&syncer.profile_path) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}

        Err(source) => {
            return Err(SyncError::ProfileWrite {
                path: syncer.profile_path.clone(),
                source,
            });
        }
    }

    Ok(match (forget, reached) {
        (true, _) => LogoutOutcome::Forgotten,
        (false, true) => LogoutOutcome::Revoked,
        (false, false) => LogoutOutcome::TokenLeft {
            device: profile.device_id,
        },
    })
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use vibecord_plugin_api::SettingSpec;
    use vibecord_sync::{SyncKey, open};

    use super::*;

    static SPECS: [SettingSpec; 1] = [SettingSpec::integer("limit", "", 5, 1, 10)];
    static PLAIN: PluginMeta = PluginMeta {
        id: "plain",
        name: "Plain",
        description: "",
        authors: &[],
        enabled_by_default: false,
        required: false,
        settings: &SPECS,
        message_commands: &[],
        chat_commands: &[],
    };
    static ALWAYS: PluginMeta = PluginMeta {
        id: "always",
        name: "Always",
        description: "",
        authors: &[],
        enabled_by_default: true,
        required: true,
        settings: &[],
        message_commands: &[],
        chat_commands: &[],
    };

    fn snapshot(value: Value) -> Snapshot {
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn only_what_this_build_accepts_is_written() {
        let metas = [&PLAIN, &ALWAYS];

        assert_eq!(
            applicable(&metas, "plain", "enabled", &json!(true)),
            Some(Write::Enabled(true))
        );
        assert_eq!(
            applicable(&metas, "plain", "limit", &json!(7)),
            Some(Write::Value(SettingValue::Integer(7)))
        );
        assert_eq!(applicable(&metas, "plain", "limit", &json!(70)), None);
        assert_eq!(applicable(&metas, "plain", "newer", &json!(1)), None);
        assert_eq!(applicable(&metas, "missing", "enabled", &json!(true)), None);
        assert_eq!(applicable(&metas, "always", "enabled", &json!(false)), None);
    }

    #[test]
    fn what_this_build_cannot_write_is_kept_for_the_others() {
        let metas = [&PLAIN];
        let base = snapshot(json!({
            "plain": { "limit": 3, "newer": "x" },
            "future-plugin": { "enabled": true }
        }));
        let file = snapshot(json!({ "plain": { "limit": 4 } }));

        let view = local_view(&file, &base, &metas);

        assert_eq!(
            view,
            snapshot(json!({
                "plain": { "limit": 4, "newer": "x" },
                "future-plugin": { "enabled": true }
            }))
        );
        assert_eq!(merge(&base, &view, &base), view);
    }

    #[test]
    fn the_login_callback_needs_its_own_state() {
        assert_eq!(
            callback_code("GET /callback?code=abc&state=s1 HTTP/1.1", "s1"),
            Some(Ok("abc".to_owned()))
        );
        assert_eq!(
            callback_code("GET /callback?code=abc&state=other HTTP/1.1", "s1"),
            Some(Err("state".to_owned()))
        );
        assert_eq!(callback_code("GET /favicon.ico HTTP/1.1", "s1"), None);
    }

    fn saved(written_at_ms: i64, document: Value) -> SavedDocument {
        SavedDocument {
            written_at_ms,
            document,
        }
    }

    #[test]
    fn a_document_changed_on_one_side_wins_and_a_clash_goes_to_the_newer() {
        let old = json!({ "tags": ["a"] });
        let base = BTreeMap::from([("tags".to_owned(), document_hash(&old))]);
        let unchanged = Documents::from([("tags".to_owned(), saved(1, old.clone()))]);
        let theirs = Documents::from([("tags".to_owned(), saved(5, json!({ "tags": ["b"] })))]);
        let ours = Documents::from([("tags".to_owned(), saved(9, json!({ "tags": ["c"] })))]);

        let pulled = merge_documents(&base, &unchanged, &theirs, true);
        let held = merge_documents(&base, &unchanged, &theirs, false);
        let kept = merge_documents(&base, &ours, &unchanged, true);
        let clash = merge_documents(&base, &ours, &theirs, true);
        let first = merge_documents(&BTreeMap::new(), &Documents::new(), &theirs, true);

        assert_eq!(pulled.merged, theirs);
        assert_eq!(
            pulled.write,
            vec![("tags".to_owned(), json!({ "tags": ["b"] }))]
        );
        assert_eq!(held.merged, theirs);
        assert!(held.write.is_empty());
        assert_eq!(held.base, base);
        assert_eq!(kept.merged, ours);
        assert!(kept.write.is_empty());
        assert_eq!(clash.merged, ours);
        assert_eq!(first.write.len(), 1);
    }

    pub(in crate::sync) mod two_machines {
        use std::sync::Arc;

        use tokio::net::TcpListener;
        use vibecord_server::{
            accept, config::ServerConfig, logins::Logins, oauth::Discord, routes::App, store::Store,
        };

        use super::*;

        pub(in crate::sync) const USER: &str = "123456789012345678";

        pub(in crate::sync) struct Machine {
            pub(in crate::sync) syncer: Syncer,
            settings: ConfigFileSettings,
            config: PathBuf,
            state: PathBuf,
        }

        impl Machine {
            fn file(&self) -> String {
                fs::read_to_string(&self.config).unwrap_or_default()
            }
        }

        async fn server(root: &Path) -> (String, Arc<App>) {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let config = ServerConfig::parse(
                Path::new("server.toml"),
                &format!(
                    r#"
                    listen = "{address}"
                    public_url = "http://{address}"
                    data_dir = {}
                    allowed_users = ["{USER}"]

                    [discord]
                    client_id = "1"
                    client_secret_file = "/nonexistent"
                    "#,
                    toml::Value::String(root.join("server").display().to_string())
                ),
            )
            .unwrap();
            let app = Arc::new(App {
                discord: Discord::new(HttpsClient::new().unwrap(), &config, String::new()),
                store: Store::open(&root.join("server")).unwrap(),
                logins: Logins::default(),
                config,
            });

            tokio::spawn(accept(listener, Arc::clone(&app), None));

            (format!("http://{address}"), app)
        }

        fn machine(
            root: &Path,
            name: &str,
            server: &str,
            app: &App,
            kdf: &KdfParams,
            key: &SyncKey,
        ) -> Machine {
            let directory = root.join(name);
            let config = directory.join("config.toml");
            let token = format!("token-of-{name}");
            let settings = ConfigFileSettings::new(config.clone());

            app.store.add_token(&token, USER).unwrap();
            save_profile(
                &profile_path(&directory),
                &Profile {
                    version: UNRESTRICTED_PROFILE_VERSION,
                    server: server.to_owned(),
                    user_id: USER.to_owned(),
                    token,
                    key: key.encoded(),
                    kdf: kdf.clone(),
                    base: Snapshot::new(),
                    documents_base: BTreeMap::new(),
                    revision: 0,
                    generation: 0,
                    synced_at_ms: 0,
                    last_failure: None,
                    excluded: BTreeSet::new(),
                    rejoining: BTreeSet::new(),
                    device_id: None,
                    pending: Vec::new(),
                    retired_salts: BTreeSet::new(),
                },
            )
            .unwrap();

            Machine {
                syncer: Syncer::new(
                    &directory,
                    &config,
                    &directory.join("plugins"),
                    settings.clone(),
                    vec![&PLAIN, &ALWAYS],
                    vec!["plain"],
                )
                .unwrap(),
                settings,
                state: directory.join("plugins"),
                config,
            }
        }

        #[tokio::test]
        async fn changes_meet_through_the_server_which_sees_only_ciphertext() {
            let root =
                std::env::temp_dir().join(format!("vibecord-sync-{}", random_token().unwrap()));
            let (url, app) = server(&root).await;
            let kdf = KdfParams {
                memory_kib: 64,
                iterations: 1,
                ..KdfParams::fresh().unwrap()
            };
            let key = kdf.derive("a long enough passphrase").unwrap();

            let first = machine(&root, "first", &url, &app, &kdf, &key);
            let second = machine(&root, "second", &url, &app, &kdf, &key);

            first
                .settings
                .apply(SettingsChange::Value {
                    plugin: "plain",
                    key: "limit",
                    value: &SettingValue::Integer(4),
                })
                .unwrap();
            second
                .settings
                .apply(SettingsChange::Enabled {
                    plugin: "plain",
                    enabled: true,
                })
                .unwrap();

            let sent = first.syncer.sync(true).await.unwrap();
            let met = second.syncer.sync(true).await.unwrap();
            let back = first.syncer.sync(true).await.unwrap();

            assert_eq!(
                sent,
                Outcome {
                    documents: 0,
                    written: 0,
                    skipped: 0,
                    pushed: true
                }
            );
            assert_eq!(
                met,
                Outcome {
                    documents: 0,
                    written: 1,
                    skipped: 0,
                    pushed: true
                }
            );
            assert_eq!(
                back,
                Outcome {
                    documents: 0,
                    written: 1,
                    skipped: 0,
                    pushed: false
                }
            );
            assert_eq!(
                file_snapshot(&Config::load(&first.config).unwrap()),
                file_snapshot(&Config::load(&second.config).unwrap())
            );
            assert!(first.file().contains("limit = 4") && first.file().contains("enabled = true"));

            let stored =
                fs::read_to_string(root.join(format!("server/accounts/{USER}.json"))).unwrap();

            assert!(!stored.contains("limit") && !stored.contains("plain"));

            let old = app.store.settings(USER).unwrap();

            second.settings.remove("plain", "limit").unwrap();
            second.syncer.sync(true).await.unwrap();
            first.syncer.sync(true).await.unwrap();

            assert!(!first.file().contains("limit"));
            assert!(!first.syncer.local_differs().unwrap());

            let tags = json!({ "version": 1, "tags": [{ "name": "hi", "content": "hello" }] });

            crate::effects::save(&first.state, "plain", &tags).unwrap();
            first.syncer.sync(true).await.unwrap();

            let brought = second.syncer.sync(true).await.unwrap();
            let on_second: Value =
                serde_json::from_slice(&fs::read(second.state.join("plain.json")).unwrap())
                    .unwrap();

            assert_eq!(brought.documents, 1);
            assert_eq!(on_second, tags);
            assert!(!second.syncer.local_differs().unwrap());

            let current = app.store.settings(USER).unwrap().revision;

            app.store
                .save_settings(USER, current, old.envelope.unwrap())
                .unwrap();

            assert!(matches!(
                first.syncer.sync(true).await,
                Err(SyncError::Rollback { .. })
            ));
            assert!(first.file().contains("enabled = true"));

            fs::remove_dir_all(root).unwrap();
        }

        pub(in crate::sync) struct Trio {
            pub(in crate::sync) root: PathBuf,
            pub(in crate::sync) url: String,
            pub(in crate::sync) app: Arc<App>,
            pub(in crate::sync) key: SyncKey,
            pub(in crate::sync) first: Machine,
            pub(in crate::sync) second: Machine,
            pub(in crate::sync) third: Machine,
        }

        pub(in crate::sync) async fn trio() -> Trio {
            let root =
                std::env::temp_dir().join(format!("vibecord-sync-{}", random_token().unwrap()));
            let (url, app) = server(&root).await;
            let kdf = KdfParams {
                memory_kib: 64,
                iterations: 1,
                ..KdfParams::fresh().unwrap()
            };
            let key = kdf.derive("a long enough passphrase").unwrap();

            let first = machine(&root, "first", &url, &app, &kdf, &key);
            let second = machine(&root, "second", &url, &app, &kdf, &key);
            let third = machine(&root, "third", &url, &app, &kdf, &key);

            Trio {
                root,
                url,
                app,
                key,
                first,
                second,
                third,
            }
        }

        impl Machine {
            pub(in crate::sync) fn profile(&self) -> Profile {
                load_profile(&self.syncer.profile_path).unwrap().unwrap()
            }

            pub(in crate::sync) fn point_at(&self, server: &str) {
                let mut profile = self.profile();

                profile.server = server.to_owned();
                save_profile(&self.syncer.profile_path, &profile).unwrap();
            }

            pub(in crate::sync) fn limit(&self, value: i64) {
                self.settings
                    .apply(SettingsChange::Value {
                        plugin: "plain",
                        key: "limit",
                        value: &SettingValue::Integer(value),
                    })
                    .unwrap();
            }

            pub(in crate::sync) fn enable(&self, plugin: &str) {
                self.settings
                    .apply(SettingsChange::Enabled {
                        plugin,
                        enabled: true,
                    })
                    .unwrap();
            }

            pub(in crate::sync) fn values(&self) -> Snapshot {
                file_snapshot(&Config::load(&self.config).unwrap())
            }

            pub(in crate::sync) fn note(&self, text: &str) {
                crate::effects::save(&self.state, "plain", &json!({ "note": text })).unwrap();
            }

            pub(in crate::sync) fn noted(&self) -> Value {
                serde_json::from_slice::<Value>(&fs::read(self.state.join("plain.json")).unwrap())
                    .unwrap()["note"]
                    .clone()
            }
        }

        impl Trio {
            pub(in crate::sync) fn shared(&self) -> Contents {
                let envelope = self.app.store.settings(USER).unwrap().envelope.unwrap();

                open(&self.key, USER, &envelope).unwrap()
            }

            pub(in crate::sync) async fn round(&self) {
                for machine in [&self.first, &self.second, &self.third, &self.first] {
                    machine.syncer.sync(true).await.unwrap();
                }
            }
        }

        pub(in crate::sync) async fn relay_saving_first(server: &str, other: Syncer) -> String {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let upstream = server.trim_start_matches("http://").to_owned();
            let mut other = Some(other);

            tokio::spawn(async move {
                while let Ok((mut client, _)) = listener.accept().await {
                    let mut method = [0; 3];

                    client.peek(&mut method).await.unwrap();

                    if &method == b"PUT"
                        && let Some(other) = other.take()
                    {
                        other.sync(true).await.unwrap();
                    }

                    let mut server = TcpStream::connect(&upstream).await.unwrap();

                    let _ = tokio::io::copy_bidirectional(&mut client, &mut server).await;
                }
            });

            format!("http://{address}")
        }

        #[tokio::test]
        async fn changes_survive_another_machine_saving_first() {
            let trio = trio().await;

            trio.first.limit(4);
            trio.first.note("old");
            trio.round().await;

            trio.first.enable("always");
            trio.second.limit(9);
            trio.second.enable("plain");
            trio.second.note("unsent");

            let path = trio.second.syncer.profile_path.clone();
            let mut profile = load_profile(&path).unwrap().unwrap();

            profile.server = relay_saving_first(&trio.url, trio.first.syncer).await;
            save_profile(&path, &profile).unwrap();
            trio.second.syncer.sync(true).await.unwrap();

            let envelope = trio.app.store.settings(USER).unwrap().envelope.unwrap();
            let shared = open(&trio.key, USER, &envelope).unwrap();
            let expected = snapshot(json!({
                "always": { "enabled": true },
                "plain": { "enabled": true, "limit": 9 },
            }));

            assert_eq!(shared.plugins, expected);
            assert_eq!(shared.documents["plain"].document["note"], "unsent");
            assert_eq!(trio.second.values(), expected);
            assert_eq!(trio.second.noted(), "unsent");
            assert!(!trio.second.syncer.local_differs().unwrap());

            fs::remove_dir_all(&trio.root).unwrap();
        }

        #[tokio::test]
        async fn a_plugin_left_out_stays_on_its_machine_while_the_others_share_it() {
            let trio = trio().await;

            trio.first.limit(4);
            trio.first.note("shared");
            trio.round().await;

            assert!(trio.second.syncer.exclude("plain").unwrap());
            assert!(!trio.second.syncer.exclude("plain").unwrap());

            trio.second.limit(9);
            trio.second.note("mine");
            trio.first.limit(6);
            trio.first.note("theirs");
            trio.round().await;

            assert_eq!(
                trio.first.values(),
                snapshot(json!({ "plain": { "limit": 6 } }))
            );
            assert_eq!(trio.third.values(), trio.first.values());
            assert_eq!(
                trio.second.values(),
                snapshot(json!({ "plain": { "limit": 9 } }))
            );
            assert_eq!(trio.third.noted(), "theirs");
            assert_eq!(trio.second.noted(), "mine");
            assert!(!trio.second.syncer.local_differs().unwrap());

            let kept = trio.shared();

            trio.second.settings.remove("plain", "limit").unwrap();
            fs::remove_file(trio.second.state.join("plain.json")).unwrap();
            trio.second.enable("always");
            trio.round().await;

            let after = trio.shared();

            assert_eq!(after.plugins["plain"], kept.plugins["plain"]);
            assert_eq!(after.documents, kept.documents);
            assert_eq!(after.plugins["always"]["enabled"], json!(true));
            assert_eq!(trio.third.values()["plain"]["limit"], json!(6));
            assert_eq!(trio.third.noted(), "theirs");
            assert_eq!(status(&trio.second.syncer).unwrap().excluded, ["plain"]);

            fs::remove_dir_all(&trio.root).unwrap();
        }

        #[tokio::test]
        async fn including_again_keeps_both_sides_and_gives_a_clash_to_the_shared_copy() {
            let trio = trio().await;

            trio.first.limit(4);
            trio.first.note("shared");
            trio.round().await;
            trio.second.syncer.exclude("plain").unwrap();
            trio.second.limit(9);
            trio.second.enable("plain");
            trio.second.note("newer here");
            trio.round().await;

            assert!(trio.second.syncer.include("plain").unwrap());
            assert!(!trio.second.syncer.include("plain").unwrap());

            trio.second.syncer.sync(false).await.unwrap();

            assert_eq!(trio.second.noted(), "newer here");
            assert_eq!(trio.shared().documents["plain"].document["note"], "shared");

            trio.round().await;

            let both = snapshot(json!({ "plain": { "enabled": true, "limit": 4 } }));

            assert_eq!(trio.first.values(), both);
            assert_eq!(trio.second.values(), both);
            assert_eq!(trio.third.values(), both);
            assert_eq!(trio.second.noted(), "shared");
            assert_eq!(trio.third.noted(), "shared");

            trio.second.limit(2);
            trio.third.settings.remove("plain", "enabled").unwrap();
            trio.third.syncer.sync(true).await.unwrap();
            trio.round().await;

            assert_eq!(
                trio.first.values(),
                snapshot(json!({ "plain": { "limit": 2 } }))
            );
            assert_eq!(trio.second.values(), trio.first.values());

            fs::remove_dir_all(&trio.root).unwrap();
        }

        #[tokio::test]
        async fn a_sync_that_cannot_finish_is_remembered_until_one_does() {
            let trio = trio().await;
            let machine = &trio.first;
            let path = machine.syncer.profile_path.clone();
            let point_at = |server: &str| {
                let mut profile = load_profile(&path).unwrap().unwrap();

                profile.server = server.to_owned();
                save_profile(&path, &profile).unwrap();
            };
            let report = ProfileReport { path: path.clone() };

            assert!(matches!(
                machine.syncer.exclude("nothing"),
                Err(SyncError::Plugin(_))
            ));

            machine.limit(4);
            point_at("http://127.0.0.1:1");

            assert!(machine.syncer.sync(true).await.is_err());

            let failure = status(&machine.syncer).unwrap().failure.unwrap();
            let shown = report.view().unwrap().failure.unwrap();

            assert_eq!(shown.reason, failure.reason);
            assert!(failure.at_ms > 0);
            assert!(!failure.reason.contains("token-of-first") && !failure.reason.contains(USER));

            point_at(&trio.url);
            machine.syncer.sync(true).await.unwrap();

            let view = report.view().unwrap();

            assert_eq!(view.failure, None);
            assert!(view.synced_at_ms.is_some());

            fs::remove_file(&path).unwrap();

            assert_eq!(report.view(), None);
            assert!(matches!(
                machine.syncer.include("plain"),
                Err(SyncError::NotLoggedIn)
            ));

            fs::remove_dir_all(&trio.root).unwrap();
        }
    }

    fn profile_text(extra: &str) -> String {
        format!(
            r#"{{"version":1,"server":"https://s","user_id":"123456","token":"tok","key":"k","kdf":{},"base":{{}},"revision":1,"generation":1,"synced_at_ms":5{extra}}}"#,
            serde_json::to_string(&KdfParams::fresh().unwrap()).unwrap()
        )
    }

    #[test]
    fn a_profile_from_before_failures_and_exclusions_loads_and_saves_unchanged() {
        let directory =
            std::env::temp_dir().join(format!("vibecord-profile-{}", random_token().unwrap()));
        let path = profile_path(&directory);

        fs::create_dir_all(&directory).unwrap();
        fs::write(&path, profile_text("")).unwrap();

        let mut profile = load_profile(&path).unwrap().unwrap();

        assert_eq!(profile.last_failure, None);
        assert!(profile.excluded.is_empty() && profile.rejoining.is_empty());

        save_profile(&path, &profile).unwrap();

        assert_eq!(load_profile(&path).unwrap().unwrap(), profile);

        profile.excluded.insert("plain".to_owned());
        save_profile(&path, &profile).unwrap();

        assert_eq!(
            load_profile(&path).unwrap().unwrap().version,
            RESTRICTED_PROFILE_VERSION
        );

        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn a_recorded_reason_leaves_out_the_answer_and_the_secrets() {
        let profile: Profile = serde_json::from_str(&profile_text("")).unwrap();
        let refused = SyncError::Refused {
            step: "settings save",
            status: 500,
            reason: "a body naming 123456".to_owned(),
        };
        let naming = SyncError::Http(HttpError::InvalidUrl {
            url: "https://tok@s/123456".to_owned(),
        });

        assert_eq!(
            failure_reason(&refused, &profile),
            "the sync server refused the settings save with HTTP 500"
        );

        let scrubbed = failure_reason(&naming, &profile);

        assert!(!scrubbed.contains("tok") && !scrubbed.contains("123456"));
    }

    #[test]
    fn servers_must_be_https_unless_on_this_machine() {
        assert_eq!(
            server_url("https://sync.example.org/").unwrap(),
            "https://sync.example.org"
        );
        assert_eq!(
            server_url("http://127.0.0.1:8471").unwrap(),
            "http://127.0.0.1:8471"
        );
        assert!(server_url("http://sync.example.org").is_err());
        assert!(server_url("sync.example.org").is_err());
    }
}
