use std::{
    fs, io,
    path::{Path, PathBuf},
};

use serde::Deserialize;

use crate::config::PhoenixConfig;

const INSTALL_PREFIX: &str = "phoenix-";
const PACKAGING_FILE: &str = "discord-packaging.json";
const FALLBACK_LAUNCHERS: &[&str] = &["Discord", "bin/discord-phoenix"];
const CLIENT_BINARY_DIRECTORY: &str = "bin";
const CLIENT_BINARY_NAME: &str = "discord-phoenix";
const DATA_DIRECTORY: &str = "phoenix";
const HAND_OFF_FILE: &str = "app.port";

#[derive(Debug, thiserror::Error)]
pub enum LocateError {
    #[error("no Discord Phoenix install found under {}", display_paths(searched))]
    NoInstall { searched: Vec<PathBuf> },
    #[error("the configured Phoenix executable {path} does not exist")]
    ConfiguredExecutableMissing { path: PathBuf },
    #[error(
        "the Phoenix install at {root} has no launcher; looked for the packaging manifest and {FALLBACK_LAUNCHERS:?}"
    )]
    NoLauncher { root: PathBuf },
}

fn display_paths(paths: &[PathBuf]) -> String {
    paths
        .iter()
        .map(|path| path.display().to_string())
        .collect::<Vec<_>>()
        .join(", ")
}

#[derive(Debug, Default, Deserialize)]
struct Packaging {
    runtime_executable: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Install {
    pub root: PathBuf,
    pub version: Vec<u64>,
    pub launcher: PathBuf,
}

impl Install {
    pub fn version_label(&self) -> String {
        if self.version.is_empty() {
            return "unknown".into();
        }

        self.version
            .iter()
            .map(u64::to_string)
            .collect::<Vec<_>>()
            .join(".")
    }

    pub fn client_binaries(&self) -> Vec<PathBuf> {
        let Ok(entries) = fs::read_dir(self.root.join(CLIENT_BINARY_DIRECTORY)) else {
            return Vec::new();
        };

        let mut binaries: Vec<PathBuf> = entries
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|path| path.is_file())
            .collect();

        binaries.sort();
        binaries
    }

    pub fn data_directory(&self) -> Option<PathBuf> {
        Some(self.root.parent()?.join(DATA_DIRECTORY))
    }

    pub fn hand_off_file(&self) -> Option<PathBuf> {
        Some(self.data_directory()?.join(HAND_OFF_FILE))
    }

    pub fn client_binary(&self) -> Option<PathBuf> {
        let preferred = self
            .root
            .join(CLIENT_BINARY_DIRECTORY)
            .join(CLIENT_BINARY_NAME);

        if preferred.is_file() {
            return Some(preferred);
        }

        self.client_binaries().into_iter().next()
    }
}

pub fn default_roots() -> Vec<PathBuf> {
    dirs::config_dir()
        .map(|directory| directory.join("discord"))
        .into_iter()
        .collect()
}

fn parse_version(name: &str) -> Option<Vec<u64>> {
    name.strip_prefix(INSTALL_PREFIX)?
        .split('.')
        .map(|part| part.parse().ok())
        .collect()
}

fn launcher_in(root: &Path) -> Option<PathBuf> {
    let packaged = fs::read_to_string(root.join(PACKAGING_FILE))
        .ok()
        .and_then(|text| serde_json::from_str::<Packaging>(&text).ok())
        .and_then(|packaging| packaging.runtime_executable);

    packaged
        .iter()
        .map(String::as_str)
        .chain(FALLBACK_LAUNCHERS.iter().copied())
        .map(|relative| root.join(relative))
        .find(|candidate| candidate.is_file())
}

fn install_root_of(executable: &Path) -> PathBuf {
    let parent = executable.parent().unwrap_or(executable);

    match parent.file_name() {
        Some(name) if name == CLIENT_BINARY_DIRECTORY => {
            parent.parent().unwrap_or(parent).to_owned()
        }

        _ => parent.to_owned(),
    }
}

pub fn locate(config: &PhoenixConfig) -> Result<Install, LocateError> {
    if let Some(executable) = &config.executable {
        if !executable.is_file() {
            return Err(LocateError::ConfiguredExecutableMissing {
                path: executable.clone(),
            });
        }

        return Ok(Install {
            root: install_root_of(executable),
            version: Vec::new(),
            launcher: executable.clone(),
        });
    }

    let roots = config.install_roots.clone().unwrap_or_else(default_roots);

    let newest = roots
        .iter()
        .filter_map(|root| fs::read_dir(root).ok())
        .flat_map(|entries| entries.filter_map(Result::ok))
        .filter(|entry| entry.path().is_dir())
        .filter_map(|entry| Some((parse_version(entry.file_name().to_str()?)?, entry.path())))
        .max_by(|(left, _), (right, _)| left.cmp(right));

    let Some((version, root)) = newest else {
        return Err(LocateError::NoInstall { searched: roots });
    };

    let launcher =
        launcher_in(&root).ok_or_else(|| LocateError::NoLauncher { root: root.clone() })?;

    Ok(Install {
        root,
        version,
        launcher,
    })
}

pub fn running_processes(root: &Path) -> io::Result<Vec<u32>> {
    let mut pids = Vec::new();

    for entry in fs::read_dir("/proc")?.filter_map(Result::ok) {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<u32>().ok())
        else {
            continue;
        };

        if fs::read_link(entry.path().join("exe"))
            .is_ok_and(|executable| executable.starts_with(root))
        {
            pids.push(pid);
        }
    }

    Ok(pids)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Scratch(PathBuf);

    impl Scratch {
        fn new(name: &str) -> Self {
            let path = std::env::temp_dir().join(format!("vibecord-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&path);

            fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn install(&self, directory: &str, files: &[(&str, &str)]) -> PathBuf {
            let root = self.0.join(directory);

            for (relative, contents) in files {
                let path = root.join(relative);

                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(path, contents).unwrap();
            }

            fs::create_dir_all(&root).unwrap();
            root
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn config_for(scratch: &Scratch) -> PhoenixConfig {
        PhoenixConfig {
            install_roots: Some(vec![scratch.0.clone()]),
            ..PhoenixConfig::default()
        }
    }

    #[test]
    fn picks_the_newest_version_numerically() {
        let scratch = Scratch::new("newest");

        scratch.install("phoenix-2.0.9", &[("bin/discord-phoenix", "")]);

        let newest = scratch.install("phoenix-2.0.101321", &[("bin/discord-phoenix", "")]);

        scratch.install("phoenix-old", &[("bin/discord-phoenix", "")]);
        scratch.install("app-1.0.174", &[("Discord", "")]);

        let install = locate(&config_for(&scratch)).unwrap();

        assert_eq!(install.root, newest);
        assert_eq!(install.version_label(), "2.0.101321");
        assert_eq!(install.launcher, newest.join("bin/discord-phoenix"));
        assert_eq!(
            install.hand_off_file(),
            Some(scratch.0.join("phoenix/app.port"))
        );
    }

    #[test]
    fn packaging_manifest_names_the_launcher() {
        let scratch = Scratch::new("packaging");
        let root = scratch.install(
            "phoenix-3.1",
            &[
                (
                    "discord-packaging.json",
                    r#"{"runtime_executable": "launch.sh", "version": 7}"#,
                ),
                ("launch.sh", ""),
                ("bin/discord-phoenix", ""),
            ],
        );

        assert_eq!(
            locate(&config_for(&scratch)).unwrap().launcher,
            root.join("launch.sh")
        );
    }

    #[test]
    fn missing_installs_are_reported_with_search_roots() {
        let scratch = Scratch::new("missing");

        assert!(matches!(
            locate(&config_for(&scratch)),
            Err(LocateError::NoInstall { searched }) if searched == vec![scratch.0.clone()]
        ));

        scratch.install("phoenix-1.0", &[("README", "")]);

        assert!(matches!(
            locate(&config_for(&scratch)),
            Err(LocateError::NoLauncher { .. })
        ));
    }

    #[test]
    fn explicit_executable_derives_its_install_root() {
        assert_eq!(
            install_root_of(Path::new("/opt/phoenix-2.0/bin/discord-phoenix")),
            PathBuf::from("/opt/phoenix-2.0")
        );
        assert_eq!(
            install_root_of(Path::new("/opt/phoenix-2.0/Discord")),
            PathBuf::from("/opt/phoenix-2.0")
        );
    }
}
