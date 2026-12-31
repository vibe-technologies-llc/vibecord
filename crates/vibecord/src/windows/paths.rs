use std::{env, fs, io, path::PathBuf};

pub const SHIM_FILE: &str = "vibecord_shim.dll";
const SHIM_OVERRIDE_ENV: &str = "VIBECORD_SHIM";

#[derive(Debug, thiserror::Error)]
pub enum PathsError {
    #[error("the platform reports no configuration directory")]
    NoConfigDirectory,
    #[error("the platform reports no local data directory")]
    NoDataDirectory,
    #[error("locating the running vibecord executable failed")]
    CurrentExecutable(#[source] io::Error),
}

#[derive(Clone, Debug)]
pub struct Paths {
    pub config_file: PathBuf,
    pub data_directory: PathBuf,
    pub inject_cache: PathBuf,
    pub inject_status: PathBuf,
    pub plugin_state: PathBuf,
    pub install_directory: PathBuf,
    pub log_file: PathBuf,
    pub previous_log_file: PathBuf,
    pub shim: PathBuf,
}

impl Paths {
    pub fn discover() -> Result<Self, PathsError> {
        let config_file = dirs::config_dir()
            .ok_or(PathsError::NoConfigDirectory)?
            .join("vibecord")
            .join("config.toml");
        let data_directory = dirs::data_local_dir()
            .ok_or(PathsError::NoDataDirectory)?
            .join("vibecord");
        let shim = match env::var_os(SHIM_OVERRIDE_ENV) {
            Some(path) => PathBuf::from(path),
            None => env::current_exe()
                .map_err(PathsError::CurrentExecutable)?
                .with_file_name(SHIM_FILE),
        };

        Ok(Self {
            config_file,
            inject_cache: data_directory.join("inject-cache.json"),
            inject_status: data_directory.join("inject-status.json"),
            plugin_state: data_directory.join("plugins"),
            install_directory: data_directory.join("bin"),
            log_file: data_directory.join("vibecord.log"),
            previous_log_file: data_directory.join("vibecord.previous.log"),
            shim,
            data_directory,
        })
    }

    pub fn lock(&self) -> io::Result<fs::File> {
        fs::create_dir_all(&self.data_directory)?;

        let file = fs::File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(self.data_directory.join("run.lock"))?;

        file.try_lock()?;
        Ok(file)
    }

    pub fn in_use(&self) -> bool {
        self.data_directory.join("run.lock").exists() && self.lock().is_err()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_live_launch_holds_the_data_lock() {
        let directory = std::env::temp_dir().join(format!("vibecord-lock-{}", std::process::id()));
        let paths = Paths {
            config_file: directory.join("config.toml"),
            inject_cache: directory.join("inject-cache.json"),
            inject_status: directory.join("inject-status.json"),
            plugin_state: directory.join("plugins"),
            install_directory: directory.join("bin"),
            log_file: directory.join("vibecord.log"),
            previous_log_file: directory.join("vibecord.previous.log"),
            shim: directory.join(SHIM_FILE),
            data_directory: directory.clone(),
        };

        assert!(!paths.in_use());

        let guard = paths.lock().unwrap();

        assert!(paths.in_use());
        assert!(paths.lock().is_err());

        drop(guard);

        assert!(!paths.in_use());

        fs::remove_file(directory.join("run.lock")).unwrap();
        fs::remove_dir(directory).unwrap();
    }
}
