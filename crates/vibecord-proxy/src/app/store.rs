use std::error::Error;

use vibecord_plugin_api::SettingValue;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SettingsChange<'a> {
    Enabled {
        plugin: &'a str,
        enabled: bool,
    },
    Value {
        plugin: &'a str,
        key: &'a str,
        value: &'a SettingValue,
    },
    Inject {
        enabled: bool,
    },
    AutomaticUpdates {
        enabled: bool,
    },
}

pub type StoreError = Box<dyn Error + Send + Sync + 'static>;

pub trait SettingsStore: Send + Sync {
    fn save(&self, change: SettingsChange<'_>) -> Result<(), StoreError>;
}

#[derive(Clone, Copy, Debug, Default)]
pub struct SessionOnlySettings;

impl SettingsStore for SessionOnlySettings {
    fn save(&self, _change: SettingsChange<'_>) -> Result<(), StoreError> {
        Ok(())
    }
}
