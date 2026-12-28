use std::{
    env, fs, io,
    path::{Path, PathBuf},
    process,
};

use crate::{effects, paths::Paths};

const BINARY_FILE: &str = "vibecord.exe";
const STAGING_FILE: &str = "vibecord.new.exe";
const REPLACED_FILE: &str = "vibecord.old.exe";

#[derive(Debug, thiserror::Error)]
pub enum InstallError {
    #[error("locating the running vibecord executable failed")]
    CurrentExecutable(#[source] io::Error),
    #[error("creating {path} failed")]
    CreateDirectory {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("copying {from} to {to} failed")]
    Copy {
        from: PathBuf,
        to: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("removing {path} failed")]
    Remove {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("removing vibecord's registration for notifications at {key} failed")]
    ForgetNotices {
        key: &'static str,
        #[source]
        source: io::Error,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Installed {
    pub binary: PathBuf,
}

impl Installed {
    pub fn describe(&self) {
        println!("installed     {}", self.binary.display());
        println!(
            "\nClose Discord, then start it with\n  & \"{}\" run --temporary-trust",
            self.binary.display()
        );
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Uninstalled {
    pub removed: Vec<PathBuf>,
    pub unregistered: Option<&'static str>,
}

impl Uninstalled {
    pub fn is_empty(&self) -> bool {
        self.removed.is_empty() && self.unregistered.is_none()
    }
}

fn move_aside(binary: &Path, aside: &Path) -> io::Result<bool> {
    let _ = fs::remove_file(aside);

    match fs::rename(binary, aside) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

fn install_from(source: &Path, directory: &Path) -> Result<Installed, InstallError> {
    let binary = directory.join(BINARY_FILE);

    if source == binary {
        return Ok(Installed { binary });
    }

    let staging = directory.join(STAGING_FILE);
    let replaced = directory.join(REPLACED_FILE);
    let failed = |error| InstallError::Copy {
        from: source.to_owned(),
        to: binary.clone(),
        source: error,
    };

    fs::create_dir_all(directory).map_err(|error| InstallError::CreateDirectory {
        path: directory.to_owned(),
        source: error,
    })?;
    fs::copy(source, &staging).map_err(failed)?;

    let moved = move_aside(&binary, &replaced).map_err(failed)?;

    if let Err(error) = fs::rename(&staging, &binary) {
        if moved {
            let _ = fs::rename(&replaced, &binary);
        }

        return Err(failed(error));
    }

    let _ = fs::remove_file(&replaced);

    Ok(Installed { binary })
}

pub fn install(paths: &Paths) -> Result<Installed, InstallError> {
    let source = env::current_exe().map_err(InstallError::CurrentExecutable)?;

    install_from(&source, &paths.install_directory)
}

fn uninstall_from(directory: &Path, discarded: &Path) -> Result<Uninstalled, InstallError> {
    let binary = directory.join(BINARY_FILE);

    let removed = move_aside(&binary, discarded)
        .or_else(|_| fs::remove_file(&binary).map(|()| true))
        .map_err(|source| InstallError::Remove {
            path: binary.clone(),
            source,
        })?;

    for leftover in [
        discarded.to_owned(),
        directory.join(STAGING_FILE),
        directory.join(REPLACED_FILE),
    ] {
        let _ = fs::remove_file(leftover);
    }

    let _ = fs::remove_dir(directory);

    Ok(Uninstalled {
        removed: removed.then_some(binary).into_iter().collect(),
        unregistered: None,
    })
}

pub fn uninstall(paths: &Paths) -> Result<Uninstalled, InstallError> {
    let discarded = env::temp_dir().join(format!("vibecord-removed-{}.exe", process::id()));

    let files = uninstall_from(&paths.install_directory, &discarded)?;
    let forgotten =
        effects::forget_registration().map_err(|source| InstallError::ForgetNotices {
            key: effects::NOTICE_KEY,
            source,
        })?;

    Ok(Uninstalled {
        unregistered: forgotten.then_some(effects::NOTICE_KEY),
        ..files
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn installs_replaces_and_removes_its_own_copy() {
        let scratch = env::temp_dir().join(format!("vibecord-install-{}", process::id()));
        let source = scratch.join("build.exe");
        let directory = scratch.join("bin");
        let discarded = scratch.join("discarded.exe");

        fs::create_dir_all(&scratch).unwrap();
        fs::write(&source, "first").unwrap();

        let installed = install_from(&source, &directory).unwrap();

        assert_eq!(fs::read(&installed.binary).unwrap(), b"first");

        fs::write(&source, "second").unwrap();
        install_from(&source, &directory).unwrap();
        install_from(&installed.binary, &directory).unwrap();

        assert_eq!(fs::read(&installed.binary).unwrap(), b"second");
        assert_eq!(fs::read_dir(&directory).unwrap().count(), 1);

        let uninstalled = uninstall_from(&directory, &discarded).unwrap();

        assert_eq!(uninstalled.removed, [installed.binary]);
        assert!(!directory.exists());
        assert!(!discarded.exists());
        assert!(uninstall_from(&directory, &discarded).unwrap().is_empty());

        fs::remove_dir_all(scratch).unwrap();
    }
}
