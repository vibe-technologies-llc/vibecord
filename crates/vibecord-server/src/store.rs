#[cfg(unix)]
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::{
    fs, io,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use vibecord_sync::{Envelope, Stored, encode, sha256};

const ACCOUNTS: &str = "accounts";
const TOKENS: &str = "tokens.json";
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
}

#[derive(Debug, PartialEq, Eq)]
pub enum Saved {
    Stored(u64),
    Conflict(u64),
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
struct TokenRecord {
    hash: String,
    user_id: String,
    created_at: u64,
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

        Ok(Self {
            root: root.to_owned(),
            writing: Mutex::new(()),
        })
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

    pub fn add_token(&self, token: &str, user_id: &str) -> Result<(), StoreError> {
        let _writing = self.writing.lock();
        let mut tokens = self.tokens()?;

        tokens.push(TokenRecord {
            hash: token_hash(token),
            user_id: user_id.to_owned(),
            created_at: now(),
        });

        self.save_tokens(&tokens)
    }

    pub fn user_of(&self, token: &str) -> Result<Option<String>, StoreError> {
        let hash = token_hash(token);

        Ok(self
            .tokens()?
            .into_iter()
            .find(|record| record.hash == hash)
            .map(|record| record.user_id))
    }

    pub fn revoke(&self, token: &str) -> Result<(), StoreError> {
        let _writing = self.writing.lock();
        let hash = token_hash(token);
        let mut tokens = self.tokens()?;

        tokens.retain(|record| record.hash != hash);
        self.save_tokens(&tokens)
    }

    pub fn settings(&self, user_id: &str) -> Result<Stored, StoreError> {
        let account: AccountFile = Self::read_json(&self.account_path(user_id))?;

        Ok(Stored {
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

        assert_eq!(store.user_of("first-secret").unwrap().as_deref(), Some("1"));
        assert_eq!(store.user_of("unknown").unwrap(), None);
        assert!(
            !fs::read_to_string(root.join(TOKENS))
                .unwrap()
                .contains("secret")
        );

        store.revoke("first-secret").unwrap();

        assert_eq!(store.user_of("first-secret").unwrap(), None);

        store.forget_account("1").unwrap();

        assert_eq!(store.user_of("second-secret").unwrap(), None);
        assert_eq!(store.user_of("other-secret").unwrap().as_deref(), Some("2"));
        assert_eq!(store.settings("1").unwrap().revision, 0);

        fs::remove_dir_all(root).unwrap();
    }
}
