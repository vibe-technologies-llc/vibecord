use std::{
    fs, io,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use crate::{Commit, UpdateError, workspace::file_error};

const VERSION: u32 = 1;

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub(crate) struct History {
    version: u32,
    #[serde(default)]
    replaced: Option<Commit>,
    #[serde(default)]
    skipped: Option<Commit>,
}

#[derive(Deserialize)]
struct Stamp {
    version: u32,
}

impl Default for History {
    fn default() -> Self {
        Self {
            version: VERSION,
            replaced: None,
            skipped: None,
        }
    }
}

impl History {
    fn load(path: &Path) -> Result<Self, UpdateError> {
        let bytes = match fs::read(path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(error) => return Err(file_error(path)(error)),
        };
        let unreadable = || UpdateError::HistoryUnreadable {
            path: path.to_owned(),
        };

        let stamp: Stamp = serde_json::from_slice(&bytes).map_err(|_| unreadable())?;

        if stamp.version > VERSION {
            return Err(UpdateError::HistoryTooNew {
                path: path.to_owned(),
                found: stamp.version,
                supported: VERSION,
            });
        }

        serde_json::from_slice(&bytes).map_err(|_| unreadable())
    }

    fn save(&self, path: &Path) -> Result<(), UpdateError> {
        let unfinished = path.with_extension("json.tmp");

        if let Some(directory) = path.parent() {
            fs::create_dir_all(directory).map_err(file_error(directory))?;
        }

        fs::write(&unfinished, serde_json::to_vec(self).unwrap_or_default())
            .map_err(file_error(&unfinished))?;
        fs::rename(&unfinished, path).map_err(file_error(path))
    }
}

#[derive(Clone, Debug)]
pub(crate) struct Record {
    path: PathBuf,
}

impl Record {
    pub fn at(path: PathBuf) -> Self {
        Self { path }
    }

    fn change(&self, edit: impl FnOnce(&mut History)) -> Result<(), UpdateError> {
        let before = match History::load(&self.path) {
            Ok(history) => history,
            Err(UpdateError::HistoryUnreadable { .. }) => History::default(),
            Err(error) => return Err(error),
        };
        let mut after = before.clone();

        edit(&mut after);

        if after == before {
            return Ok(());
        }

        after.save(&self.path)
    }

    pub fn replaced(&self, from: Option<&Commit>, to: &Commit) -> Result<(), UpdateError> {
        self.change(|history| {
            if let Some(from) = from.filter(|from| *from != to) {
                history.replaced = Some(from.clone());
            }

            if history.skipped.as_ref() == Some(to) {
                history.skipped = None;
            }
        })
    }

    pub fn previous(&self, installed: Option<&Commit>) -> Result<Commit, UpdateError> {
        History::load(&self.path)?
            .replaced
            .filter(|replaced| Some(replaced) != installed)
            .ok_or(UpdateError::NoPreviousVersion)
    }

    pub fn skip(&self, commit: &Commit) -> Result<(), UpdateError> {
        self.change(|history| history.skipped = Some(commit.clone()))
    }

    pub fn unskip(&self) -> Result<(), UpdateError> {
        self.change(|history| history.skipped = None)
    }

    pub fn skipped(&self) -> Result<Option<Commit>, UpdateError> {
        Ok(History::load(&self.path)?.skipped)
    }
}

#[cfg(test)]
mod tests {
    use std::env;

    use super::*;

    fn commit(digit: char) -> Commit {
        Commit::parse(&digit.to_string().repeat(40)).unwrap()
    }

    fn scratch(name: &str) -> (PathBuf, Record) {
        let directory =
            env::temp_dir().join(format!("vibecord-history-{name}-{}", std::process::id()));
        let record = Record::at(directory.join("history.json"));

        (directory, record)
    }

    #[test]
    fn the_replaced_version_is_what_going_back_returns_to() {
        let (directory, record) = scratch("replaced");

        assert!(matches!(
            record.previous(None),
            Err(UpdateError::NoPreviousVersion)
        ));

        record.replaced(Some(&commit('a')), &commit('b')).unwrap();
        record.replaced(Some(&commit('b')), &commit('b')).unwrap();
        record.replaced(None, &commit('c')).unwrap();

        assert_eq!(record.previous(Some(&commit('b'))).unwrap(), commit('a'));
        assert!(matches!(
            record.previous(Some(&commit('a'))),
            Err(UpdateError::NoPreviousVersion)
        ));

        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn a_version_left_behind_stays_skipped_until_it_is_installed_again() {
        let (directory, record) = scratch("skipped");

        record.skip(&commit('b')).unwrap();
        record.replaced(Some(&commit('b')), &commit('a')).unwrap();

        assert_eq!(record.skipped().unwrap(), Some(commit('b')));

        record.replaced(Some(&commit('a')), &commit('b')).unwrap();

        assert_eq!(record.skipped().unwrap(), None);

        record.skip(&commit('a')).unwrap();
        record.unskip().unwrap();

        assert_eq!(record.skipped().unwrap(), None);

        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn a_damaged_record_starts_over_and_a_newer_one_is_left_alone() {
        let (directory, record) = scratch("damaged");
        let path = directory.join("history.json");

        fs::create_dir_all(&directory).unwrap();
        fs::write(&path, "nonsense").unwrap();

        assert!(matches!(
            record.skipped(),
            Err(UpdateError::HistoryUnreadable { .. })
        ));

        record.skip(&commit('a')).unwrap();

        assert_eq!(record.skipped().unwrap(), Some(commit('a')));

        let newer = r#"{"version":2,"shape":"unknown"}"#;

        fs::write(&path, newer).unwrap();

        assert!(matches!(
            record.skip(&commit('b')),
            Err(UpdateError::HistoryTooNew { found: 2, .. })
        ));
        assert_eq!(fs::read_to_string(&path).unwrap(), newer);

        fs::remove_dir_all(directory).unwrap();
    }
}
