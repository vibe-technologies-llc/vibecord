use std::{
    env, fs, io,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use crate::{Built, Commit, UpdateError, history::Record};

const APP_DIRECTORY: &str = "vibecord";
const INSTALL_DIRECTORY: &str = "bin";

pub fn install_directory() -> Result<PathBuf, UpdateError> {
    Ok(dirs::data_local_dir()
        .ok_or(UpdateError::NoDataDirectory)?
        .join(APP_DIRECTORY)
        .join(INSTALL_DIRECTORY))
}

pub fn installed_binary() -> Result<PathBuf, UpdateError> {
    Ok(install_directory()?.join(binary_name()))
}

pub(crate) fn binary_name() -> String {
    format!("{APP_DIRECTORY}{}", env::consts::EXE_SUFFIX)
}

pub(crate) fn file_error(path: &Path) -> impl FnOnce(io::Error) -> UpdateError {
    let path = path.to_owned();

    move |source| UpdateError::File { path, source }
}

pub(crate) fn remove_directory(path: &Path) -> Result<(), UpdateError> {
    match fs::remove_dir_all(path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(file_error(path)(error)),
        _ => Ok(()),
    }
}

#[derive(Deserialize, Serialize)]
struct Ready {
    commit: Commit,
    binary: PathBuf,
}

#[derive(Clone, Debug)]
pub(crate) struct Workspace {
    root: PathBuf,
}

impl Workspace {
    pub fn discover() -> Result<Self, UpdateError> {
        let root = dirs::cache_dir()
            .ok_or(UpdateError::NoCacheDirectory)?
            .join(APP_DIRECTORY)
            .join("build");

        Ok(Self { root })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn source(&self) -> PathBuf {
        self.root.join("source")
    }

    pub fn unpacking(&self) -> PathBuf {
        self.root.join("unpacking")
    }

    pub fn archive(&self) -> PathBuf {
        self.root.join("source.tar.gz")
    }

    pub fn target(&self) -> PathBuf {
        self.root.join("target")
    }

    pub fn toolchain(&self) -> PathBuf {
        self.root.join("toolchain")
    }

    pub fn log(&self) -> PathBuf {
        self.root.join("build.log")
    }

    fn ready_file(&self) -> PathBuf {
        self.root.join("ready.json")
    }

    pub fn history(&self) -> Record {
        Record::at(self.root.join("history.json"))
    }

    pub fn lock(&self) -> Result<fs::File, UpdateError> {
        let path = self.root.join("build.lock");

        fs::create_dir_all(&self.root).map_err(file_error(&self.root))?;

        let file = fs::File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&path)
            .map_err(file_error(&path))?;

        match file.try_lock() {
            Ok(()) => Ok(file),
            Err(fs::TryLockError::WouldBlock) => Err(UpdateError::Busy),
            Err(fs::TryLockError::Error(source)) => Err(file_error(&path)(source)),
        }
    }

    pub fn ready(&self) -> Option<Built> {
        let ready: Ready = serde_json::from_slice(&fs::read(self.ready_file()).ok()?).ok()?;

        ready.binary.is_file().then_some(Built {
            commit: ready.commit,
            binary: ready.binary,
        })
    }

    pub fn mark_ready(&self, built: &Built) -> Result<(), UpdateError> {
        let path = self.ready_file();
        let ready = Ready {
            commit: built.commit.clone(),
            binary: built.binary.clone(),
        };

        fs::write(&path, serde_json::to_vec(&ready).unwrap_or_default()).map_err(file_error(&path))
    }

    pub fn forget_ready(&self) -> Result<(), UpdateError> {
        let path = self.ready_file();

        match fs::remove_file(&path) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => Err(file_error(&path)(error)),
            _ => Ok(()),
        }
    }
}

#[cfg(test)]
impl Workspace {
    pub fn at(root: PathBuf) -> Self {
        Self { root }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_ready_build_is_remembered_while_its_binary_exists() {
        let root = env::temp_dir().join(format!("vibecord-ready-{}", std::process::id()));
        let workspace = Workspace::at(root.clone());

        let lock = workspace.lock().unwrap();
        let built = Built {
            commit: Commit::parse(&"a".repeat(40)).unwrap(),
            binary: root.join("vibecord"),
        };

        assert!(matches!(workspace.lock(), Err(UpdateError::Busy)));

        fs::write(&built.binary, "").unwrap();
        workspace.mark_ready(&built).unwrap();

        assert_eq!(workspace.ready(), Some(built.clone()));

        fs::remove_file(&built.binary).unwrap();

        assert_eq!(workspace.ready(), None);

        workspace.forget_ready().unwrap();
        workspace.forget_ready().unwrap();
        drop(lock);
        fs::remove_dir_all(root).unwrap();
    }
}
