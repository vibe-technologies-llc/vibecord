use std::{
    fs, io,
    path::{Path, PathBuf},
};

use parking_lot::Mutex;
use toml_edit::{DocumentMut, Item, Table, value};
use vibecord_plugin_api::SettingValue;
use vibecord_proxy::{SettingsChange, SettingsStore, StoreError};

use crate::config::{self, CURRENT_VERSION, ENABLED_KEY, INJECT_KEY, PLUGINS_KEY, VERSION_KEY};

const TEMPORARY_SUFFIX: &str = "vibecord-saving";

#[derive(Debug, thiserror::Error)]
pub enum SaveError {
    #[error("reading {path} failed")]
    Read {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("{path} is not valid TOML")]
    Parse {
        path: PathBuf,
        #[source]
        source: toml_edit::TomlError,
    },
    #[error(
        "{path} is at config version {found} and saving needs version {current}; change it by hand"
    )]
    OtherVersion {
        path: PathBuf,
        found: i64,
        current: i64,
    },
    #[error("`{key}` in {path} is not a table, so the setting cannot be written under it")]
    NotATable { path: PathBuf, key: String },
    #[error("writing {path} failed")]
    Write {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
}

pub struct ConfigFileSettings {
    path: PathBuf,
    writing: Mutex<()>,
}

impl ConfigFileSettings {
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            writing: Mutex::new(()),
        }
    }

    pub fn apply(&self, change: SettingsChange<'_>) -> Result<(), SaveError> {
        let _writing = self.writing.lock();

        let text = match fs::read_to_string(&self.path) {
            Ok(text) => text,
            Err(error) if error.kind() == io::ErrorKind::NotFound => String::new(),
            Err(source) => {
                return Err(SaveError::Read {
                    path: self.path.clone(),
                    source,
                });
            }
        };

        let updated = updated_document(&self.path, &text, change)?;

        write_atomically(&self.path, &updated)
    }
}

impl SettingsStore for ConfigFileSettings {
    fn save(&self, change: SettingsChange<'_>) -> Result<(), StoreError> {
        self.apply(change).map_err(Into::into)
    }
}

fn updated_document(
    path: &Path,
    text: &str,
    change: SettingsChange<'_>,
) -> Result<String, SaveError> {
    let mut document: DocumentMut = text.parse().map_err(|source| SaveError::Parse {
        path: path.to_owned(),
        source,
    })?;

    match document.get(VERSION_KEY).and_then(Item::as_integer) {
        None => {
            document.insert(VERSION_KEY, value(CURRENT_VERSION));
            document.sort_values_by(|left, _, right, _| {
                (left.get() != VERSION_KEY).cmp(&(right.get() != VERSION_KEY))
            });
        }
        Some(found)
            if found > CURRENT_VERSION || !config::migrate(document.as_table_mut(), found) =>
        {
            return Err(SaveError::OtherVersion {
                path: path.to_owned(),
                found,
                current: CURRENT_VERSION,
            });
        }
        Some(found) if found < CURRENT_VERSION => {
            if let Some(version) = document.get_mut(VERSION_KEY).and_then(Item::as_value_mut) {
                let decor = version.decor().clone();

                *version = toml_edit::Value::from(CURRENT_VERSION);
                *version.decor_mut() = decor;
            }
        }
        Some(_) => {}
    }

    let (plugin, key, stored) = match change {
        SettingsChange::Enabled { plugin, enabled } => (plugin, ENABLED_KEY, value(enabled)),
        SettingsChange::Value { plugin, key, value } => (plugin, key, item_for(value)),
        SettingsChange::Inject { enabled } => {
            let inject = table_at(path, document.as_table_mut(), INJECT_KEY, INJECT_KEY)?;

            inject.insert(ENABLED_KEY, value(enabled));

            return Ok(document.to_string());
        }
    };

    let plugins = table_at(path, document.as_table_mut(), PLUGINS_KEY, PLUGINS_KEY)?;

    plugins.set_implicit(true);

    let table = table_at(path, plugins, plugin, &format!("{PLUGINS_KEY}.{plugin}"))?;

    table.insert(key, stored);

    Ok(document.to_string())
}

fn table_at<'a>(
    path: &Path,
    parent: &'a mut Table,
    key: &str,
    dotted: &str,
) -> Result<&'a mut Table, SaveError> {
    parent
        .entry(key)
        .or_insert_with(|| Item::Table(Table::new()))
        .as_table_mut()
        .ok_or_else(|| SaveError::NotATable {
            path: path.to_owned(),
            key: dotted.to_owned(),
        })
}

fn item_for(setting: &SettingValue) -> Item {
    match setting {
        SettingValue::Bool(flag) => value(*flag),
        SettingValue::Integer(number) => value(*number),
        SettingValue::Text(text) => value(text.as_str()),
    }
}

fn write_atomically(path: &Path, contents: &str) -> Result<(), SaveError> {
    let write_error = |source| SaveError::Write {
        path: path.to_owned(),
        source,
    };

    if let Some(directory) = path.parent() {
        fs::create_dir_all(directory).map_err(write_error)?;
    }

    let temporary = path.with_extension(TEMPORARY_SUFFIX);

    fs::write(&temporary, contents).map_err(write_error)?;
    fs::rename(&temporary, path).map_err(write_error)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;

    fn update(text: &str, change: SettingsChange<'_>) -> String {
        updated_document(Path::new("config.toml"), text, change).unwrap()
    }

    #[test]
    fn the_inject_switch_lands_in_its_own_section_and_keeps_comments() {
        let written = update(
            "version = 3\n\n# mine\n[inject]\nenabled = true\n\n[plugins.silent-typing]\nenabled = true\n",
            SettingsChange::Inject { enabled: false },
        );

        assert_eq!(
            written,
            "version = 3\n\n# mine\n[inject]\nenabled = false\n\n[plugins.silent-typing]\nenabled = true\n"
        );
        assert!(
            !Config::parse(Path::new("config.toml"), &written)
                .unwrap()
                .inject
                .enabled
        );

        let fresh = update("", SettingsChange::Inject { enabled: false });

        assert_eq!(fresh, "version = 3\n\n[inject]\nenabled = false\n");
    }

    #[test]
    fn writes_into_a_fresh_file_with_the_version_first() {
        let written = update(
            "",
            SettingsChange::Enabled {
                plugin: "silent-typing",
                enabled: true,
            },
        );

        assert_eq!(
            written,
            "version = 3\n\n[plugins.silent-typing]\nenabled = true\n"
        );

        let config = Config::parse(Path::new("config.toml"), &written).unwrap();

        assert_eq!(
            config.plugins["silent-typing"]["enabled"],
            toml::Value::Boolean(true)
        );
    }

    #[test]
    fn keeps_comments_and_other_sections() {
        let original = "# my setup\nversion = 3\n\n[inject]\nenabled = false # not yet\n\n[plugins.message-logger]\ncache_size = 900\n";

        let written = update(
            original,
            SettingsChange::Value {
                plugin: "message-logger",
                key: "deleted_style",
                value: &SettingValue::Text("subtext".into()),
            },
        );

        assert_eq!(
            written,
            "# my setup\nversion = 3\n\n[inject]\nenabled = false # not yet\n\n[plugins.message-logger]\ncache_size = 900\ndeleted_style = \"subtext\"\n"
        );

        let rewritten = update(
            &written,
            SettingsChange::Value {
                plugin: "message-logger",
                key: "cache_size",
                value: &SettingValue::Integer(1200),
            },
        );

        assert!(rewritten.contains("cache_size = 1200\n"));
        assert!(rewritten.contains("enabled = false # not yet"));
    }

    #[test]
    fn an_older_file_is_upgraded_in_place_before_the_change() {
        let written = update(
            "# mine\nversion = 1\n\n[plugins.message-logger]\nignore_self = false # log me\n\n# music\n[plugins.last-fm-rich-presence]\nusername = \"listener\"\n",
            SettingsChange::Value {
                plugin: "message-logger",
                key: "cache_size",
                value: &SettingValue::Integer(900),
            },
        );

        assert!(written.starts_with("# mine\nversion = 3\n"));
        assert!(
            written.contains("# music\n[plugins.music-rich-presence]\nusername = \"listener\"\n")
        );
        assert!(!written.contains("last-fm"));
        assert!(!written.contains("ignore_self"));
        assert!(written.contains("ignore_own_edits = false"));
        assert!(written.contains("ignore_own_deletes = false"));
        assert!(written.contains("cache_size = 900"));
        assert!(Config::parse(Path::new("config.toml"), &written).is_ok());
    }

    #[test]
    fn refuses_other_versions_and_misshapen_tables() {
        let change = SettingsChange::Enabled {
            plugin: "no-track",
            enabled: false,
        };

        assert!(matches!(
            updated_document(Path::new("c.toml"), "version = 4\n", change),
            Err(SaveError::OtherVersion { found: 4, .. })
        ));
        assert!(matches!(
            updated_document(Path::new("c.toml"), "version = 0\n", change),
            Err(SaveError::OtherVersion { found: 0, .. })
        ));
        assert!(matches!(
            updated_document(Path::new("c.toml"), "plugins = 3\n", change),
            Err(SaveError::NotATable { key, .. }) if key == "plugins"
        ));
    }

    #[test]
    fn saves_land_on_disk() {
        let directory =
            std::env::temp_dir().join(format!("vibecord-settings-{}", std::process::id()));
        let path = directory.join("config.toml");
        let store = ConfigFileSettings::new(path.clone());

        store
            .save(SettingsChange::Enabled {
                plugin: "experiments",
                enabled: true,
            })
            .unwrap();

        let config = Config::load(&path).unwrap();

        assert_eq!(
            config.plugins["experiments"]["enabled"],
            toml::Value::Boolean(true)
        );

        fs::remove_dir_all(directory).unwrap();
    }
}
