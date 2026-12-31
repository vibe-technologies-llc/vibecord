use std::{
    collections::HashMap,
    fs, io,
    path::{Path, PathBuf},
};

#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
#[cfg(windows)]
use std::time::UNIX_EPOCH;

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};

pub const CACHE_PATH_ENV: &str = "VIBECORD_INJECT_CACHE";

#[derive(Clone, Debug, Hash, PartialEq, Eq, Deserialize, Serialize)]
#[serde(tag = "scan", rename_all = "kebab-case")]
pub enum Query {
    Data { needle: Vec<u8> },
    DataPath { needle: Vec<u8> },
    Words { from: usize, to: usize },
    Leas { targets: Vec<usize> },
    Calls { slots: Vec<usize> },
    Code { pattern: String },
    Unique { pattern: String },
    Shape { pattern: String },
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct Identity {
    image: PathBuf,
    bytes: u64,
    modified: i64,
    modified_nanos: i64,
    device: u64,
    inode: u64,
    scans: String,
}

impl Identity {
    pub fn of(image: &Path) -> Result<Self, io::Error> {
        let metadata = fs::metadata(image)?;

        #[cfg(unix)]
        let fields = (
            metadata.size(),
            metadata.mtime(),
            metadata.mtime_nsec(),
            metadata.dev(),
            metadata.ino(),
        );

        #[cfg(windows)]
        let fields = {
            let modified = metadata.modified()?;
            let (seconds, nanos) = match modified.duration_since(UNIX_EPOCH) {
                Ok(duration) => (
                    i64::try_from(duration.as_secs()).unwrap_or(i64::MAX),
                    i64::from(duration.subsec_nanos()),
                ),
                Err(error) => (
                    -i64::try_from(error.duration().as_secs()).unwrap_or(i64::MAX),
                    -i64::from(error.duration().subsec_nanos()),
                ),
            };

            (metadata.len(), seconds, nanos, 0, 0)
        };

        Ok(Self {
            image: image.to_owned(),
            bytes: fields.0,
            modified: fields.1,
            modified_nanos: fields.2,
            device: fields.3,
            inode: fields.4,
            scans: env!("VIBECORD_INJECT_SCANS").to_owned(),
        })
    }
}

#[derive(Debug, Deserialize, Serialize)]
struct Answer {
    query: Query,
    sites: Vec<usize>,
}

#[derive(Debug, Deserialize, Serialize)]
struct MemoFile {
    identity: Identity,
    answers: Vec<Answer>,
}

#[derive(Debug, Default)]
struct Book {
    known: HashMap<Query, Vec<usize>>,
    kept: HashMap<Query, Vec<usize>>,
    scanned: bool,
}

#[derive(Debug)]
pub struct Memo {
    path: PathBuf,
    identity: Identity,
    book: Mutex<Book>,
}

impl Memo {
    pub fn open(path: PathBuf, identity: Identity) -> Self {
        let known = fs::read(&path)
            .ok()
            .and_then(|text| serde_json::from_slice::<MemoFile>(&text).ok())
            .filter(|file| file.identity == identity)
            .map(|file| {
                file.answers
                    .into_iter()
                    .map(|answer| (answer.query, answer.sites))
                    .collect()
            })
            .unwrap_or_default();

        Self {
            path,
            identity,
            book: Mutex::new(Book {
                known,
                ..Book::default()
            }),
        }
    }

    pub fn recall(&self, query: &Query) -> Option<Vec<usize>> {
        self.book.lock().known.get(query).cloned()
    }

    pub fn keep(&self, query: Query, sites: Vec<usize>, scanned: bool) {
        let mut book = self.book.lock();

        book.scanned |= scanned;
        book.kept.insert(query, sites);
    }

    pub fn distrust(&self) {
        let mut book = self.book.lock();

        book.known.clear();
        book.scanned = true;
    }

    pub fn is_warm(&self) -> bool {
        !self.book.lock().known.is_empty()
    }

    pub fn is_stale(&self) -> bool {
        let book = self.book.lock();

        book.scanned || book.kept.len() != book.known.len()
    }

    pub fn save(&self) -> Result<(), io::Error> {
        if !self.is_stale() {
            return Ok(());
        }

        let mut answers: Vec<Answer> = self
            .book
            .lock()
            .kept
            .iter()
            .map(|(query, sites)| Answer {
                query: query.clone(),
                sites: sites.clone(),
            })
            .collect();

        answers.sort_by_key(|answer| serde_json::to_string(&answer.query).unwrap_or_default());

        let file = MemoFile {
            identity: self.identity.clone(),
            answers,
        };
        let text = serde_json::to_vec(&file).map_err(io::Error::other)?;

        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent)?;
        }

        let staging = self.path.with_extension("json.tmp");

        fs::write(&staging, text)?;
        fs::rename(&staging, &self.path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let directory = std::env::temp_dir().join(format!(
            "vibecord-memo-{name}-{}-{}",
            std::process::id(),
            unique_suffix()
        ));

        fs::create_dir_all(&directory).unwrap();

        directory
    }

    fn unique_suffix() -> u128 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    }

    fn identity(directory: &Path) -> Identity {
        let image = directory.join("image");

        fs::write(&image, b"code").unwrap();

        Identity::of(&image).unwrap()
    }

    #[test]
    fn answers_survive_a_save_for_the_same_image() {
        let directory = scratch("same");
        let identity = identity(&directory);
        let path = directory.join("cache.json");
        let query = Query::Data {
            needle: b"KEY".to_vec(),
        };

        let first = Memo::open(path.clone(), identity.clone());

        assert_eq!(first.recall(&query), None);

        first.keep(query.clone(), vec![4, 8], true);
        first.save().unwrap();

        let second = Memo::open(path, identity);

        assert_eq!(second.recall(&query), Some(vec![4, 8]));

        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn another_image_starts_empty() {
        let directory = scratch("other");
        let path = directory.join("cache.json");
        let query = Query::Words { from: 1, to: 2 };

        let first = Memo::open(path.clone(), identity(&directory));

        first.keep(query.clone(), vec![16], true);
        first.save().unwrap();

        let other_image = directory.join("other");

        fs::write(&other_image, b"different code").unwrap();

        let second = Memo::open(path, Identity::of(&other_image).unwrap());

        assert_eq!(second.recall(&query), None);

        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn a_launch_that_only_recalls_writes_nothing() {
        let directory = scratch("recall");
        let identity = identity(&directory);
        let path = directory.join("cache.json");
        let query = Query::Code {
            pattern: "48 8b".into(),
        };

        let first = Memo::open(path.clone(), identity.clone());

        first.keep(query.clone(), vec![32], true);
        first.save().unwrap();

        let second = Memo::open(path, identity);
        let recalled = second.recall(&query).unwrap();

        second.keep(query, recalled, false);

        assert!(!second.is_stale());

        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn unused_answers_are_dropped_at_the_next_save() {
        let directory = scratch("prune");
        let identity = identity(&directory);
        let path = directory.join("cache.json");
        let kept = Query::Leas { targets: vec![1] };
        let dropped = Query::Calls { slots: vec![2] };

        let first = Memo::open(path.clone(), identity.clone());

        first.keep(kept.clone(), vec![3], true);
        first.keep(dropped.clone(), vec![4], true);
        first.save().unwrap();

        let second = Memo::open(path.clone(), identity.clone());

        second.keep(kept.clone(), second.recall(&kept).unwrap(), false);

        assert!(second.is_stale());

        second.save().unwrap();

        let third = Memo::open(path, identity);

        assert_eq!(third.recall(&kept), Some(vec![3]));
        assert_eq!(third.recall(&dropped), None);

        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn distrust_forgets_every_answer() {
        let directory = scratch("distrust");
        let identity = identity(&directory);
        let path = directory.join("cache.json");
        let query = Query::Unique {
            pattern: "e8".into(),
        };

        let first = Memo::open(path.clone(), identity.clone());

        first.keep(query.clone(), vec![5], true);
        first.save().unwrap();

        let second = Memo::open(path, identity);

        second.distrust();

        assert_eq!(second.recall(&query), None);
        assert!(second.is_stale());

        fs::remove_dir_all(directory).unwrap();
    }
}
