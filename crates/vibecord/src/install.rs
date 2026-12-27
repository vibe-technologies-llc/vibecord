use std::{
    fs, io,
    path::{Path, PathBuf},
};

use crate::{
    autostart::{self, AutostartError},
    launch::{self, LaunchError},
    paths::{Paths, SHIM_FILE},
};

const BINARY_FILE: &str = "vibecord";
const MANAGED_KEY: &str = "X-Vibecord-Managed=true";
const STAGING_SUFFIX: &str = ".vibecord-new";

#[derive(Debug, thiserror::Error)]
pub enum InstallError {
    #[error("locating the running vibecord executable failed")]
    CurrentExecutable(#[source] io::Error),
    #[error(
        "the interposition library {path} is missing; build the whole workspace (`cargo build --workspace`) before installing"
    )]
    ShimMissing { path: PathBuf },
    #[error(transparent)]
    Shim(#[from] LaunchError),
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
    #[error("reading {path} failed")]
    ReadEntry {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error(
        "{path} exists and was not written by vibecord; move it away so vibecord can put its own Discord entry there"
    )]
    ForeignEntry { path: PathBuf },
    #[error("writing {path} failed")]
    WriteEntry {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error(transparent)]
    Autostart(#[from] AutostartError),
    #[error("removing {path} failed")]
    Remove {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Installed {
    pub binary: PathBuf,
    pub shim: PathBuf,
    pub entry: PathBuf,
    pub autostart: Option<PathBuf>,
}

impl Installed {
    pub fn describe(&self) {
        println!("installed     {}", self.binary.display());
        println!("              {}", self.shim.display());
        println!("menu entry    {}", self.entry.display());

        if let Some(autostart) = &self.autostart {
            println!("autostart     {}", autostart.display());
        }

        println!(
            "\nDiscord's menu entry, discord:// links and Discord's own start-at-login entry now start Discord through vibecord. Run `vibecord install` again after rebuilding to update the installed copy."
        );
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Uninstalled {
    pub removed: Vec<PathBuf>,
    pub restored: Option<PathBuf>,
}

impl Uninstalled {
    pub fn is_empty(&self) -> bool {
        self.removed.is_empty() && self.restored.is_none()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EntryState {
    Missing,
    Managed { binary_present: bool },
    Foreign,
}

const EXEC_RESERVED: &[char] = &[
    ' ', '\t', '\n', '"', '\'', '\\', '>', '<', '~', '|', '&', ';', '$', '*', '?', '#', '(', ')',
    '`', '%', '=',
];

pub fn exec_argument(path: &Path) -> String {
    let path = path.to_string_lossy();

    if !path.contains(EXEC_RESERVED) {
        return path.into_owned();
    }

    let mut quoted = String::from("\"");

    for character in path.chars() {
        match character {
            '"' | '`' | '$' => {
                quoted.push_str("\\\\");
                quoted.push(character);
            }

            '\\' => quoted.push_str("\\\\\\\\"),
            '%' => quoted.push_str("%%"),
            other => quoted.push(other),
        }
    }

    quoted.push('"');
    quoted
}

pub fn desktop_entry(binary: &Path) -> String {
    format!(
        "[Desktop Entry]\n\
         Name=Discord\n\
         GenericName=Internet Messenger\n\
         Comment=Discord with vibecord's plugins\n\
         Exec={} run -- %u\n\
         Icon=discord\n\
         Type=Application\n\
         Categories=Network;InstantMessaging;\n\
         MimeType=x-scheme-handler/discord;\n\
         StartupWMClass=discord\n\
         {MANAGED_KEY}\n",
        exec_argument(binary)
    )
}

pub fn is_managed(contents: &str) -> bool {
    contents.lines().any(|line| line.trim() == MANAGED_KEY)
}

fn entry_state(entry: &Path, binary: &Path) -> Result<EntryState, InstallError> {
    match fs::read_to_string(entry) {
        Ok(contents) if is_managed(&contents) => Ok(EntryState::Managed {
            binary_present: binary.is_file(),
        }),
        Ok(_) => Ok(EntryState::Foreign),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(EntryState::Missing),
        Err(source) => Err(InstallError::ReadEntry {
            path: entry.to_owned(),
            source,
        }),
    }
}

pub fn state(paths: &Paths) -> Result<EntryState, InstallError> {
    entry_state(
        &paths.desktop_entry,
        &paths.install_directory.join(BINARY_FILE),
    )
}

fn staged(path: &Path) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_owned();

    name.push(STAGING_SUFFIX);
    path.with_file_name(name)
}

fn create_directory(path: &Path) -> Result<(), InstallError> {
    fs::create_dir_all(path).map_err(|source| InstallError::CreateDirectory {
        path: path.to_owned(),
        source,
    })
}

fn copy_replacing(from: &Path, to: &Path) -> Result<(), InstallError> {
    let staging = staged(to);
    let failed = |source| InstallError::Copy {
        from: from.to_owned(),
        to: to.to_owned(),
        source,
    };

    fs::copy(from, &staging).map_err(failed)?;
    fs::rename(&staging, to).map_err(failed)
}

fn write_replacing(path: &Path, contents: &str) -> Result<(), InstallError> {
    let staging = staged(path);
    let failed = |source| InstallError::WriteEntry {
        path: path.to_owned(),
        source,
    };

    fs::write(&staging, contents).map_err(failed)?;
    fs::rename(&staging, path).map_err(failed)
}

pub fn installed_binary(paths: &Paths) -> Option<PathBuf> {
    let binary = paths.install_directory.join(BINARY_FILE);

    matches!(
        entry_state(&paths.desktop_entry, &binary),
        Ok(EntryState::Managed {
            binary_present: true
        })
    )
    .then_some(binary)
}

pub fn install_from(
    source_binary: &Path,
    install_directory: &Path,
    entry: &Path,
    autostart_entry: &Path,
) -> Result<Installed, InstallError> {
    let source_shim = source_binary.with_file_name(SHIM_FILE);

    if !source_shim.is_file() {
        return Err(InstallError::ShimMissing { path: source_shim });
    }

    launch::check_shim(&source_shim)?;

    let binary = install_directory.join(BINARY_FILE);
    let shim = install_directory.join(SHIM_FILE);

    if entry_state(entry, &binary)? == EntryState::Foreign {
        return Err(InstallError::ForeignEntry {
            path: entry.to_owned(),
        });
    }

    create_directory(install_directory)?;

    if source_binary != binary {
        copy_replacing(&source_shim, &shim)?;
        copy_replacing(source_binary, &binary)?;
    }

    if let Some(applications) = entry.parent() {
        create_directory(applications)?;
    }

    write_replacing(entry, &desktop_entry(&binary))?;

    let autostart =
        autostart::take_over(autostart_entry, &binary)?.then(|| autostart_entry.to_owned());

    Ok(Installed {
        binary,
        shim,
        entry: entry.to_owned(),
        autostart,
    })
}

pub fn install(paths: &Paths) -> Result<Installed, InstallError> {
    let source = std::env::current_exe().map_err(InstallError::CurrentExecutable)?;

    install_from(
        &source,
        &paths.install_directory,
        &paths.desktop_entry,
        &paths.autostart_entry,
    )
}

fn remove_if_present(path: &Path) -> Result<bool, InstallError> {
    match fs::remove_file(path) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(source) => Err(InstallError::Remove {
            path: path.to_owned(),
            source,
        }),
    }
}

pub fn uninstall_from(
    install_directory: &Path,
    entry: &Path,
    autostart_entry: &Path,
) -> Result<Uninstalled, InstallError> {
    let binary = install_directory.join(BINARY_FILE);
    let mut removed = Vec::new();

    let restored = autostart::give_back(autostart_entry)?.then(|| autostart_entry.to_owned());

    if matches!(entry_state(entry, &binary)?, EntryState::Managed { .. })
        && remove_if_present(entry)?
    {
        removed.push(entry.to_owned());
    }

    for file in [binary, install_directory.join(SHIM_FILE)] {
        if remove_if_present(&file)? {
            removed.push(file);
        }
    }

    let _ = fs::remove_dir(install_directory);

    Ok(Uninstalled { removed, restored })
}

pub fn uninstall(paths: &Paths) -> Result<Uninstalled, InstallError> {
    uninstall_from(
        &paths.install_directory,
        &paths.desktop_entry,
        &paths.autostart_entry,
    )
}

#[cfg(test)]
mod tests {
    use vibecord_inject::FINGERPRINT_TAG;

    use super::*;

    struct Scratch(PathBuf);

    impl Scratch {
        fn new(name: &str) -> Self {
            let path = std::env::temp_dir()
                .join(format!("vibecord-install-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&path);

            fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn build(&self, fingerprint: &str) -> PathBuf {
            let build = self.0.join("target");

            fs::create_dir_all(&build).unwrap();

            let binary = build.join(BINARY_FILE);

            fs::write(&binary, b"\x7fELF vibecord").unwrap();
            fs::write(build.join(SHIM_FILE), format!("\x7fELF {fingerprint}\0")).unwrap();

            binary
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn exec_arguments_are_quoted_only_when_they_must_be() {
        assert_eq!(
            exec_argument(Path::new("/home/user/.local/share/vibecord/bin/vibecord")),
            "/home/user/.local/share/vibecord/bin/vibecord"
        );
        assert_eq!(
            exec_argument(Path::new("/odd dir/$x/100%/vibecord")),
            "\"/odd dir/\\\\$x/100%%/vibecord\""
        );
    }

    #[test]
    fn the_entry_launches_through_vibecord_and_keeps_discord_links() {
        let entry = desktop_entry(Path::new("/opt/vc/vibecord"));

        assert!(entry.contains("Exec=/opt/vc/vibecord run -- %u\n"));
        assert!(entry.contains("MimeType=x-scheme-handler/discord;\n"));
        assert!(is_managed(&entry));
        assert!(!is_managed("[Desktop Entry]\nExec=/usr/bin/discord\n"));
    }

    #[test]
    fn installs_both_files_and_an_entry_then_removes_only_its_own() {
        let scratch = Scratch::new("round-trip");

        let source = scratch.build(FINGERPRINT_TAG);
        let install_directory = scratch.0.join("data/vibecord/bin");
        let entry = scratch.0.join("share/applications/discord.desktop");
        let autostart = scratch.0.join("config/autostart/discord.desktop");
        let phoenix_entry = "[Desktop Entry]\nExec=/usr/share/discord/discord\n";

        fs::create_dir_all(autostart.parent().unwrap()).unwrap();
        fs::write(&autostart, phoenix_entry).unwrap();

        let installed = install_from(&source, &install_directory, &entry, &autostart).unwrap();

        assert_eq!(fs::read(&installed.binary).unwrap(), b"\x7fELF vibecord");
        assert!(installed.shim.is_file());
        assert_eq!(installed.autostart.as_deref(), Some(autostart.as_path()));
        assert!(
            fs::read_to_string(&autostart)
                .unwrap()
                .contains("vibecord/bin/vibecord run\n")
        );
        assert_eq!(
            entry_state(&entry, &installed.binary).unwrap(),
            EntryState::Managed {
                binary_present: true
            }
        );

        let again = install_from(&source, &install_directory, &entry, &autostart).unwrap();

        assert_eq!(again.autostart, None);
        assert_eq!(again.binary, installed.binary);

        let uninstalled = uninstall_from(&install_directory, &entry, &autostart).unwrap();

        assert_eq!(uninstalled.removed.len(), 3);
        assert_eq!(uninstalled.restored.as_deref(), Some(autostart.as_path()));
        assert_eq!(fs::read_to_string(&autostart).unwrap(), phoenix_entry);
        assert!(!entry.exists());
        assert!(!install_directory.exists());
    }

    #[test]
    fn refuses_to_replace_an_entry_it_did_not_write() {
        let scratch = Scratch::new("foreign");

        let source = scratch.build(FINGERPRINT_TAG);
        let install_directory = scratch.0.join("bin");
        let entry = scratch.0.join("discord.desktop");

        fs::write(&entry, "[Desktop Entry]\nExec=/usr/bin/discord\n").unwrap();

        assert!(matches!(
            install_from(
                &source,
                &install_directory,
                &entry,
                &scratch.0.join("a.desktop")
            ),
            Err(InstallError::ForeignEntry { .. })
        ));
        assert!(!install_directory.exists());

        uninstall_from(&install_directory, &entry, &scratch.0.join("a.desktop")).unwrap();

        assert!(entry.is_file());
    }

    #[test]
    fn refuses_a_stale_shim() {
        let scratch = Scratch::new("stale");

        let source = scratch.build("vibecord-inject-fingerprint:old;");

        assert!(matches!(
            install_from(
                &source,
                &scratch.0.join("bin"),
                &scratch.0.join("e.desktop"),
                &scratch.0.join("a.desktop")
            ),
            Err(InstallError::Shim(LaunchError::StaleShim { .. }))
        ));
    }
}
