use std::{
    ffi::{OsStr, OsString},
    fs, io,
    os::unix::ffi::{OsStrExt, OsStringExt},
    path::{Path, PathBuf},
};

use serde::Deserialize;
use vibecord_surface::{install_version, is_same_client, path_in_install, starts_a_helper};

use crate::config::PhoenixConfig;

const PACKAGING_FILE: &str = "discord-packaging.json";
const FALLBACK_LAUNCHERS: &[&str] = &["Discord", "bin/discord-phoenix"];
const CLIENT_BINARY_DIRECTORY: &str = "bin";
const CLIENT_BINARY_NAME: &str = "discord-phoenix";
const DATA_DIRECTORY: &str = "phoenix";
const HAND_OFF_FILE: &str = "app.port";
const DELETED_MARK: &[u8] = b" (deleted)";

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
    #[error("the Phoenix install at {root} has no client binary under {CLIENT_BINARY_DIRECTORY}/")]
    NoClientBinary { root: PathBuf },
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
        .filter_map(|entry| Some((install_version(entry.file_name().to_str()?)?, entry.path())))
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Process {
    pub pid: u32,
    pub executable: PathBuf,
    pub first_argument: Option<OsString>,
}

impl Process {
    fn read(pid: u32) -> Option<Self> {
        let executable = fs::read_link(format!("/proc/{pid}/exe")).ok()?;
        let command_line = fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default();

        Some(Self {
            pid,
            executable: without_deleted_mark(executable),
            first_argument: command_line
                .split(|&byte| byte == 0)
                .nth(1)
                .filter(|argument| !argument.is_empty())
                .map(|argument| OsString::from_vec(argument.to_vec())),
        })
    }

    pub fn is_helper(&self) -> bool {
        self.first_argument.as_deref().is_some_and(starts_a_helper)
    }

    pub fn was_given(&self, variable: &str, value: &str) -> bool {
        let wanted = format!("{variable}={value}");

        fs::read(format!("/proc/{}/environ", self.pid)).is_ok_and(|environment| {
            environment
                .split(|&byte| byte == 0)
                .any(|entry| entry == wanted.as_bytes())
        })
    }
}

fn without_deleted_mark(executable: PathBuf) -> PathBuf {
    executable
        .as_os_str()
        .as_bytes()
        .strip_suffix(DELETED_MARK)
        .map(|path| PathBuf::from(OsStr::from_bytes(path)))
        .unwrap_or(executable)
}

fn processes(wanted: impl Fn(&Path) -> bool) -> io::Result<Vec<Process>> {
    Ok(fs::read_dir("/proc")?
        .filter_map(Result::ok)
        .filter_map(|entry| entry.file_name().to_str()?.parse().ok())
        .filter_map(Process::read)
        .filter(|process| wanted(&process.executable))
        .collect())
}

pub fn running_processes(root: &Path) -> io::Result<Vec<u32>> {
    let running = processes(|executable| path_in_install(root, executable).is_some())?;

    Ok(running.into_iter().map(|process| process.pid).collect())
}

pub fn running_clients(root: &Path, client: &Path) -> io::Result<Vec<Process>> {
    processes(|executable| is_same_client(root, client, executable))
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
    fn a_process_is_known_by_its_executable_arguments_and_environment() {
        let this = Process::read(std::process::id()).unwrap();

        assert_eq!(this.executable, std::env::current_exe().unwrap());
        assert!(!this.is_helper());
        assert!(!this.was_given("VIBECORD_TEST_NEVER_SET", "1"));
        assert_eq!(
            without_deleted_mark("/d/phoenix-2.0.1/bin/discord-phoenix (deleted)".into()),
            PathBuf::from("/d/phoenix-2.0.1/bin/discord-phoenix")
        );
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
