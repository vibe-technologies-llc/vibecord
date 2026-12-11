use std::{env, path::PathBuf};

const APP_DIRECTORY: &str = "vibecord";
const SHIM_FILE: &str = "libvibecord_shim.so";
const CONTROL_SOCKET_FILE: &str = "control.sock";
const SHIM_OVERRIDE_ENV: &str = "VIBECORD_SHIM";

#[derive(Debug, thiserror::Error)]
pub enum PathsError {
    #[error("the platform reports no configuration directory")]
    NoConfigDirectory,
    #[error("the platform reports no local data directory")]
    NoDataDirectory,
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
    pub control_socket: PathBuf,
}

impl Paths {
    pub fn discover() -> Result<Self, PathsError> {
        let config_directory = dirs::config_dir()
            .ok_or(PathsError::NoConfigDirectory)?
            .join(APP_DIRECTORY);
        let data_directory = dirs::data_local_dir()
            .ok_or(PathsError::NoDataDirectory)?
            .join(APP_DIRECTORY);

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
            data_directory,
            shim,
        })
    }
}
