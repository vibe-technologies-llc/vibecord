use std::{env, path::PathBuf};

const APP_DIRECTORY: &str = "vibecord";
pub const SHIM_FILE: &str = "libvibecord_shim.so";
const INSTALL_DIRECTORY: &str = "bin";
const APPLICATIONS_DIRECTORY: &str = "applications";
const AUTOSTART_DIRECTORY: &str = "autostart";
const DESKTOP_ENTRY_FILE: &str = "discord.desktop";
const CONTROL_SOCKET_FILE: &str = "control.sock";
const PLUGIN_STATE_DIRECTORY: &str = "plugins";
const SHIM_OVERRIDE_ENV: &str = "VIBECORD_SHIM";

#[derive(Debug, thiserror::Error)]
pub enum PathsError {
    #[error("the platform reports no configuration directory")]
    NoConfigDirectory,
    #[error("the platform reports no local data directory")]
    NoDataDirectory,
    #[error("the platform reports no shared data directory for desktop entries")]
    NoApplicationsDirectory,
    #[error("locating the running vibecord executable failed")]
    CurrentExecutable(#[source] std::io::Error),
}

#[derive(Clone, Debug)]
pub struct Paths {
    pub config_file: PathBuf,
    pub data_directory: PathBuf,
    pub authority_key: PathBuf,
    pub authority_certificate: PathBuf,
    pub trust_bundle: PathBuf,
    pub shim: PathBuf,
    pub inject_status: PathBuf,
    pub inject_cache: PathBuf,
    pub inject_crashes: PathBuf,
    pub control_socket: PathBuf,
    pub plugin_state: PathBuf,
    pub install_directory: PathBuf,
    pub log_file: PathBuf,
    pub previous_log_file: PathBuf,
    pub desktop_entry: PathBuf,
    pub autostart_entry: PathBuf,
}

impl Paths {
    pub fn discover() -> Result<Self, PathsError> {
        let config_home = dirs::config_dir().ok_or(PathsError::NoConfigDirectory)?;
        let config_directory = config_home.join(APP_DIRECTORY);
        let autostart_entry = config_home
            .join(AUTOSTART_DIRECTORY)
            .join(DESKTOP_ENTRY_FILE);
        let data_directory = dirs::data_local_dir()
            .ok_or(PathsError::NoDataDirectory)?
            .join(APP_DIRECTORY);
        let desktop_entry = dirs::data_dir()
            .ok_or(PathsError::NoApplicationsDirectory)?
            .join(APPLICATIONS_DIRECTORY)
            .join(DESKTOP_ENTRY_FILE);

        let shim = match env::var_os(SHIM_OVERRIDE_ENV) {
            Some(path) => PathBuf::from(path),
            None => env::current_exe()
                .map_err(PathsError::CurrentExecutable)?
                .with_file_name(SHIM_FILE),
        };

        let control_socket = dirs::runtime_dir()
            .map_or_else(
                || data_directory.clone(),
                |runtime| runtime.join(APP_DIRECTORY),
            )
            .join(CONTROL_SOCKET_FILE);

        Ok(Self {
            control_socket,
            config_file: config_directory.join("config.toml"),
            authority_key: data_directory.join("authority.key.pem"),
            authority_certificate: data_directory.join("authority.pem"),
            trust_bundle: data_directory.join("trust-bundle.pem"),
            inject_status: data_directory.join("inject-status.json"),
            inject_cache: data_directory.join("inject-cache.json"),
            inject_crashes: data_directory.join("inject-crashes.json"),
            plugin_state: data_directory.join(PLUGIN_STATE_DIRECTORY),
            install_directory: data_directory.join(INSTALL_DIRECTORY),
            log_file: data_directory.join("vibecord.log"),
            previous_log_file: data_directory.join("vibecord.previous.log"),
            desktop_entry,
            autostart_entry,
            data_directory,
            shim,
        })
    }
}
