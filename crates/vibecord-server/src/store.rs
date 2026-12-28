#[cfg(unix)]
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::{
    fs, io,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use vibecord_sync::{
    DeviceEntry, Envelope, RandomError, SealedName, encode, random_device_id, sha256,
};

const ACCOUNTS: &str = "accounts";
const TOKENS: &str = "tokens.json";
const SECONDS_PER_DAY: u64 = 24 * 60 * 60;
const PARTIAL_SUFFIX: &str = "partial";
#[cfg(unix)]
const PRIVATE_DIRECTORY: u32 = 0o700;
#[cfg(unix)]
const PRIVATE_FILE: u32 = 0o600;

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("preparing the data directory {path} failed")]
    Prepare {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("reading {path} failed")]
    Read {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("{path} is not a file vibecord-server wrote")]
    Corrupt {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },
    #[error("writing {path} failed")]
    Write {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("making a device id failed")]
    DeviceId(#[from] RandomError),
}

#[derive(Debug, PartialEq, Eq)]
pub enum Revocation {
    Revoked,
    Unknown,
    OwnDevice,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SignedIn {
    pub user_id: String,
    pub device: String,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Saved {
    Stored(u64),
    Conflict(u64),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    pub revision: u64,
    pub envelope: Option<Envelope>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
struct TokenRecord {
    #[serde(default)]
    id: String,
    hash: String,
    user_id: String,
    created_at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_used_day: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    name: Option<SealedName>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
struct AccountFile {
    revision: u64,
    envelope: Option<Envelope>,
    updated_at: u64,
}

pub struct Store {
    root: PathBuf,
    writing: Mutex<()>,
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

fn today() -> u64 {
    now() / SECONDS_PER_DAY
}

pub fn token_hash(token: &str) -> String {
    encode(&sha256(token.as_bytes()))
}

impl Store {
    pub fn open(root: &Path) -> Result<Self, StoreError> {
        let accounts = root.join(ACCOUNTS);
        let prepare = |path: &Path| -> Result<(), StoreError> {
            let failed = |source| StoreError::Prepare {
                path: path.to_owned(),
                source,
            };

            fs::create_dir_all(path).map_err(failed)?;
            #[cfg(unix)]
            fs::set_permissions(path, fs::Permissions::from_mode(PRIVATE_DIRECTORY))
                .map_err(failed)?;

            Ok(())
        };

        prepare(root)?;
        prepare(&accounts)?;

        let store = Self {
            root: root.to_owned(),
            writing: Mutex::new(()),
        };

        store.identify_old_tokens()?;

        Ok(store)
    }

    fn identify_old_tokens(&self) -> Result<(), StoreError> {
        let _writing = self.writing.lock();
        let mut tokens = self.tokens()?;
        let mut identified = false;

        for record in tokens.iter_mut().filter(|record| record.id.is_empty()) {
            record.id = random_device_id()?;
            identified = true;
        }

        if identified {
            self.save_tokens(&tokens)?;
        }

        Ok(())
    }

    fn account_path(&self, user_id: &str) -> PathBuf {
        self.root.join(ACCOUNTS).join(format!("{user_id}.json"))
    }

    fn read_json<T: for<'de> Deserialize<'de> + Default>(path: &Path) -> Result<T, StoreError> {
        match fs::read(path) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(|source| StoreError::Corrupt {
                path: path.to_owned(),
                source,
            }),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(T::default()),
            Err(source) => Err(StoreError::Read {
                path: path.to_owned(),
                source,
            }),
        }
    }

    fn write_json(path: &Path, value: &impl Serialize) -> Result<(), StoreError> {
        let partial = path.with_extension(PARTIAL_SUFFIX);
        let failed = |source| StoreError::Write {
            path: path.to_owned(),
            source,
        };
        let bytes = serde_json::to_vec(value).unwrap_or_default();

        let mut options = fs::OpenOptions::new();

        #[cfg(unix)]
        options.mode(PRIVATE_FILE);

        options
            .write(true)
            .create(true)
            .truncate(true)
            .open(&partial)
            .and_then(|mut file| {
                io::Write::write_all(&mut file, &bytes).and_then(|()| file.sync_all())
            })
            .map_err(failed)?;

        fs::rename(&partial, path).map_err(failed)
    }

    fn tokens(&self) -> Result<Vec<TokenRecord>, StoreError> {
        Self::read_json(&self.root.join(TOKENS))
    }

    fn save_tokens(&self, tokens: &[TokenRecord]) -> Result<(), StoreError> {
        Self::write_json(&self.root.join(TOKENS), &tokens)
    }

    pub fn add_token(&self, token: &str, user_id: &str) -> Result<String, StoreError> {
        let _writing = self.writing.lock();
        let mut tokens = self.tokens()?;
        let id = random_device_id()?;

        tokens.push(TokenRecord {
            id: id.clone(),
            hash: token_hash(token),
            user_id: user_id.to_owned(),
            created_at: now(),
            last_used_day: Some(today()),
            name: None,
        });
        self.save_tokens(&tokens)?;

        Ok(id)
    }

    pub fn signed_in(&self, token: &str) -> Result<Option<SignedIn>, StoreError> {
        let hash = token_hash(token);

        Ok(self
            .tokens()?
            .into_iter()
            .find(|record| record.hash == hash)
            .map(|record| SignedIn {
                user_id: record.user_id,
                device: record.id,
            }))
    }

    pub fn mark_used(&self, token: &str) -> Result<(), StoreError> {
        self.mark_used_on(token, today())
    }

    fn mark_used_on(&self, token: &str, day: u64) -> Result<(), StoreError> {
        let hash = token_hash(token);
        let is_stale =
            |record: &TokenRecord| record.hash == hash && record.last_used_day != Some(day);

        if !self.tokens()?.iter().any(is_stale) {
            return Ok(());
        }

        let _writing = self.writing.lock();
        let mut tokens = self.tokens()?;

        for record in tokens.iter_mut().filter(|record| is_stale(record)) {
            record.last_used_day = Some(day);
        }

        self.save_tokens(&tokens)
    }

    pub fn devices(&self, asking: &SignedIn) -> Result<Vec<DeviceEntry>, StoreError> {
        Ok(self
            .tokens()?
            .into_iter()
            .filter(|record| record.user_id == asking.user_id)
            .map(|record| DeviceEntry {
                current: record.id == asking.device,
                id: record.id,
                created_at: record.created_at,
                last_used_day: record.last_used_day,
                name: record.name,
            })
            .collect())
    }

    pub fn name_device(
        &self,
        user_id: &str,
        device: &str,
        name: SealedName,
    ) -> Result<bool, StoreError> {
        let _writing = self.writing.lock();
        let mut tokens = self.tokens()?;

        let Some(record) = tokens
            .iter_mut()
            .find(|record| record.user_id == user_id && record.id == device)
        else {
            return Ok(false);
        };

        record.name = Some(name);
        self.save_tokens(&tokens)?;

        Ok(true)
    }

    pub fn revoke_device(&self, asking: &SignedIn, device: &str) -> Result<Revocation, StoreError> {
        if asking.device == device {
            return Ok(Revocation::OwnDevice);
        }

        let _writing = self.writing.lock();
        let mut tokens = self.tokens()?;

        let before = tokens.len();

        tokens.retain(|record| record.user_id != asking.user_id || record.id != device);

        if tokens.len() == before {
            return Ok(Revocation::Unknown);
        }

        self.save_tokens(&tokens)?;

        Ok(Revocation::Revoked)
    }

    pub fn revoke(&self, token: &str) -> Result<(), StoreError> {
        let _writing = self.writing.lock();
        let hash = token_hash(token);
        let mut tokens = self.tokens()?;

        tokens.retain(|record| record.hash != hash);
        self.save_tokens(&tokens)
    }

    pub fn settings(&self, user_id: &str) -> Result<Settings, StoreError> {
        let account: AccountFile = Self::read_json(&self.account_path(user_id))?;

        Ok(Settings {
            revision: account.revision,
            envelope: account.envelope,
        })
    }

    pub fn save_settings(
        &self,
        user_id: &str,
        if_revision: u64,
        envelope: Envelope,
    ) -> Result<Saved, StoreError> {
        let _writing = self.writing.lock();
        let path = self.account_path(user_id);
        let account: AccountFile = Self::read_json(&path)?;

        if account.revision != if_revision {
            return Ok(Saved::Conflict(account.revision));
        }

        let revision = account.revision + 1;

        Self::write_json(
            &path,
            &AccountFile {
                revision,
                envelope: Some(envelope),
                updated_at: now(),
            },
        )?;

        Ok(Saved::Stored(revision))
    }

    pub fn forget_account(&self, user_id: &str) -> Result<(), StoreError> {
        let _writing = self.writing.lock();
        let path = self.account_path(user_id);

        match fs::remove_file(&path) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(source) => return Err(StoreError::Write { path, source }),
        }

        let mut tokens = self.tokens()?;

        tokens.retain(|record| record.user_id != user_id);
        self.save_tokens(&tokens)
    }
}

#[cfg(test)]
mod tests {
    use vibecord_sync::KdfParams;

    use super::*;

    fn envelope(tag: &str) -> Envelope {
        Envelope {
            format: 1,
            kdf: KdfParams {
                algorithm: "argon2id".into(),
                memory_kib: 64,
                iterations: 1,
                parallelism: 1,
                salt: "c2FsdHNhbHRzYWx0c2FsdA".into(),
            },
            nonce: tag.into(),
            ciphertext: tag.into(),
        }
    }

    fn scratch() -> PathBuf {
        std::env::temp_dir().join(format!(
            "vibecord-server-store-{}-{}",
            std::process::id(),
            vibecord_sync::random_token().unwrap()
        ))
    }

    fn user_of(store: &Store, token: &str) -> Option<String> {
        store.signed_in(token).unwrap().map(|signed| signed.user_id)
    }

    fn sealed(tag: &str) -> SealedName {
        SealedName {
            nonce: tag.into(),
            ciphertext: tag.into(),
        }
    }

    #[test]
    fn tokens_from_before_ids_get_one_once_and_keep_working() {
        let root = scratch();
        let old = format!(
            r#"[{{"hash":"{}","user_id":"1","created_at":5}},{{"hash":"{}","user_id":"1","created_at":6}}]"#,
            token_hash("first"),
            token_hash("second")
        );

        fs::create_dir_all(&root).unwrap();
        fs::write(root.join(TOKENS), old).unwrap();

        let store = Store::open(&root).unwrap();
        let written = fs::read(root.join(TOKENS)).unwrap();
        let first = store.signed_in("first").unwrap().unwrap();
        let second = store.signed_in("second").unwrap().unwrap();

        let listed = store.devices(&first).unwrap();

        assert!(vibecord_sync::is_device_id(&first.device));
        assert_ne!(first.device, second.device);
        assert_eq!((listed[0].created_at, listed[1].created_at), (5, 6));
        assert_eq!(listed[0].last_used_day, None);

        let reopened = Store::open(&root).unwrap();

        assert_eq!(fs::read(root.join(TOKENS)).unwrap(), written);
        assert_eq!(reopened.signed_in("first").unwrap().unwrap(), first);

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_device_reaches_only_its_own_accounts_records() {
        let root = scratch();
        let store = Store::open(&root).unwrap();

        store.add_token("mine", "1").unwrap();

        let lost = store.add_token("lost", "1").unwrap();
        let foreign = store.add_token("foreign", "2").unwrap();
        let mine = store.signed_in("mine").unwrap().unwrap();

        assert!(store.name_device("1", &lost, sealed("a")).unwrap());
        assert!(!store.name_device("1", &foreign, sealed("a")).unwrap());

        let listed = store.devices(&mine).unwrap();
        let sent = serde_json::to_string(&listed).unwrap();

        assert_eq!(listed.len(), 2);
        assert_eq!((listed[0].current, listed[1].current), (true, false));
        assert_eq!(listed[1].name, Some(sealed("a")));
        assert!(!sent.contains(&token_hash("lost")) && !sent.contains(&foreign));

        assert_eq!(
            store.revoke_device(&mine, &foreign).unwrap(),
            Revocation::Unknown
        );
        assert_eq!(
            store.revoke_device(&mine, &mine.device).unwrap(),
            Revocation::OwnDevice
        );
        assert_eq!(
            store.revoke_device(&mine, &lost).unwrap(),
            Revocation::Revoked
        );
        assert_eq!(
            store.revoke_device(&mine, &lost).unwrap(),
            Revocation::Unknown
        );
        assert_eq!(user_of(&store, "lost"), None);
        assert_eq!(user_of(&store, "foreign").as_deref(), Some("2"));

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn use_is_recorded_by_the_day_and_never_brings_a_revoked_token_back() {
        let root = scratch();
        let store = Store::open(&root).unwrap();

        store.add_token("mine", "1").unwrap();
        store.mark_used_on("mine", 20_000).unwrap();

        let mine = store.signed_in("mine").unwrap().unwrap();
        let written = fs::metadata(root.join(TOKENS)).unwrap().modified().unwrap();

        store.mark_used_on("mine", 20_000).unwrap();

        assert_eq!(store.devices(&mine).unwrap()[0].last_used_day, Some(20_000));
        assert_eq!(
            fs::metadata(root.join(TOKENS)).unwrap().modified().unwrap(),
            written
        );

        store.revoke("mine").unwrap();
        store.mark_used_on("mine", 20_001).unwrap();

        assert_eq!(user_of(&store, "mine"), None);

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn saves_need_the_current_revision_and_files_stay_private() {
        let root = scratch();
        let store = Store::open(&root).unwrap();

        assert_eq!(store.settings("1").unwrap().revision, 0);
        assert_eq!(
            store.save_settings("1", 0, envelope("a")).unwrap(),
            Saved::Stored(1)
        );
        assert_eq!(
            store.save_settings("1", 0, envelope("b")).unwrap(),
            Saved::Conflict(1)
        );
        assert_eq!(
            store.save_settings("1", 1, envelope("c")).unwrap(),
            Saved::Stored(2)
        );
        assert_eq!(store.settings("1").unwrap().envelope, Some(envelope("c")));
        assert_eq!(store.settings("2").unwrap().envelope, None);

        #[cfg(unix)]
        {
            let mode = fs::metadata(root.join("accounts/1.json"))
                .unwrap()
                .permissions()
                .mode();
            let dir_mode = fs::metadata(&root).unwrap().permissions().mode();

            assert_eq!(mode & 0o777, PRIVATE_FILE);
            assert_eq!(dir_mode & 0o777, PRIVATE_DIRECTORY);
        }

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn tokens_are_kept_only_as_hashes_and_forgetting_an_account_drops_them() {
        let root = scratch();
        let store = Store::open(&root).unwrap();

        store.add_token("first-secret", "1").unwrap();
        store.add_token("second-secret", "1").unwrap();
        store.add_token("other-secret", "2").unwrap();
        store.save_settings("1", 0, envelope("a")).unwrap();

        assert_eq!(user_of(&store, "first-secret").as_deref(), Some("1"));
        assert_eq!(user_of(&store, "unknown"), None);
        assert!(
            !fs::read_to_string(root.join(TOKENS))
                .unwrap()
                .contains("secret")
        );

        store.revoke("first-secret").unwrap();

        assert_eq!(user_of(&store, "first-secret"), None);

        store.forget_account("1").unwrap();

        assert_eq!(user_of(&store, "second-secret"), None);
        assert_eq!(user_of(&store, "other-secret").as_deref(), Some("2"));
        assert_eq!(store.settings("1").unwrap().revision, 0);

        fs::remove_dir_all(root).unwrap();
    }
}
