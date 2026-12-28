use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
};

use serde::Deserialize;
use tracing::warn;
use vibecord_control::known::fix_discord;
use vibecord_plugin_api::{Plugin, PluginSettings, SettingsError, TextRule};
use vibecord_proxy::HostedPlugin;
use vibecord_surface::SurfaceOverrides;

mod questify_lists;
mod switch_lists;

pub const CURRENT_VERSION: i64 = MIGRATIONS.len() as i64 + 1;

const MIGRATIONS: &[fn(&mut toml_edit::Table)] = &[
    split_own_message_logging,
    rename_last_fm_rich_presence,
    drop_switches_of_required_plugins,
    drop_removed_plugins,
    rename_hide_open_dm_bubble,
    settings_as_lists_and_checked_addresses,
    switch_lists::migrate,
];

const MESSAGE_LOGGER: &str = "message-logger";
const RETIRED_IGNORE_SELF: &str = "ignore_self";
const OWN_LOGGING_KEYS: [&str; 2] = ["ignore_own_edits", "ignore_own_deletes"];
const RETIRED_LAST_FM: &str = "last-fm-rich-presence";
const MUSIC_RICH_PRESENCE: &str = "music-rich-presence";
const MADE_REQUIRED_IN_VERSION_4: [&str; 2] = ["no-track", "hide-client-mods"];
const REMOVED_IN_VERSION_5: [&str; 1] = ["platform-spoof"];
const RETIRED_HIDE_OPEN_DM_BUBBLE: &str = "hide-open-dm-bubble";
const REPLACE_GOOGLE_SEARCH: &str = "replace-google-search";
const CUSTOM_SEARCH_URL: &str = "custom_url";
const SEARCH_PLACEHOLDER: &str = "%s";

pub const VERSION_KEY: &str = "version";
pub const PLUGINS_KEY: &str = "plugins";
pub const ENABLED_KEY: &str = "enabled";
pub const INJECT_KEY: &str = "inject";
pub const UPDATE_KEY: &str = "update";
pub const AUTOMATIC_KEY: &str = "automatic";

pub fn migrate(table: &mut toml_edit::Table, found: i64) -> bool {
    let Ok(first_step) = usize::try_from(found - 1) else {
        return false;
    };

    for step in MIGRATIONS.iter().skip(first_step) {
        step(table);
    }

    true
}

fn split_own_message_logging(table: &mut toml_edit::Table) {
    let Some(logger) = table
        .get_mut(PLUGINS_KEY)
        .and_then(toml_edit::Item::as_table_like_mut)
        .and_then(|plugins| plugins.get_mut(MESSAGE_LOGGER))
        .and_then(toml_edit::Item::as_table_like_mut)
    else {
        return;
    };
    let Some(ignore_self) = logger.remove(RETIRED_IGNORE_SELF) else {
        return;
    };

    for key in OWN_LOGGING_KEYS {
        if !logger.contains_key(key) {
            logger.insert(key, ignore_self.clone());
        }
    }
}

fn rename_plugin(table: &mut toml_edit::Table, retired: &str, current: &str) {
    let Some(plugins) = table
        .get_mut(PLUGINS_KEY)
        .and_then(toml_edit::Item::as_table_like_mut)
    else {
        return;
    };

    if plugins.contains_key(current) {
        return;
    }

    if let Some(moved) = plugins.remove(retired) {
        plugins.insert(current, moved);
    }
}

fn rename_last_fm_rich_presence(table: &mut toml_edit::Table) {
    rename_plugin(table, RETIRED_LAST_FM, MUSIC_RICH_PRESENCE);
}

fn rename_hide_open_dm_bubble(table: &mut toml_edit::Table) {
    rename_plugin(table, RETIRED_HIDE_OPEN_DM_BUBBLE, fix_discord::ID);
}

fn settings_as_lists_and_checked_addresses(table: &mut toml_edit::Table) {
    if let Some(questify) = questify_lists::questify_table(table) {
        questify_lists::migrate(questify);
    }

    drop_unusable_search_address(table);
}

fn drop_unusable_search_address(table: &mut toml_edit::Table) {
    let rule = TextRule::UrlTemplate {
        placeholder: SEARCH_PLACEHOLDER,
    };

    let Some(search) = table
        .get_mut(PLUGINS_KEY)
        .and_then(toml_edit::Item::as_table_like_mut)
        .and_then(|plugins| plugins.get_mut(REPLACE_GOOGLE_SEARCH))
        .and_then(toml_edit::Item::as_table_like_mut)
    else {
        return;
    };

    let unusable = search
        .get(CUSTOM_SEARCH_URL)
        .and_then(toml_edit::Item::as_str)
        .is_some_and(|address| !rule.accepts(address));

    if unusable {
        search.remove(CUSTOM_SEARCH_URL);
    }
}

fn drop_switches_of_required_plugins(table: &mut toml_edit::Table) {
    let Some(plugins) = table
        .get_mut(PLUGINS_KEY)
        .and_then(toml_edit::Item::as_table_like_mut)
    else {
        return;
    };

    for id in MADE_REQUIRED_IN_VERSION_4 {
        if let Some(plugin) = plugins
            .get_mut(id)
            .and_then(toml_edit::Item::as_table_like_mut)
        {
            plugin.remove(ENABLED_KEY);
        }
    }
}

fn drop_removed_plugins(table: &mut toml_edit::Table) {
    let Some(plugins) = table
        .get_mut(PLUGINS_KEY)
        .and_then(toml_edit::Item::as_table_like_mut)
    else {
        return;
    };

    for id in REMOVED_IN_VERSION_5 {
        plugins.remove(id);
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("reading {path} failed")]
    Read {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("{path} is not valid TOML")]
    Syntax {
        path: PathBuf,
        #[source]
        source: Box<toml_edit::TomlError>,
    },
    #[error("{path} does not have the shape of a vibecord config")]
    Parse {
        path: PathBuf,
        #[source]
        source: Box<toml::de::Error>,
    },
    #[error(
        "{path} has `version = {found}`, but this build understands versions up to {supported}; update vibecord"
    )]
    UnsupportedVersion {
        path: PathBuf,
        found: i64,
        supported: i64,
    },
    #[error("{path} has `version = {found}`, which is not a valid config version")]
    InvalidVersion { path: PathBuf, found: i64 },
    #[error("`plugins.{plugin}.enabled` must be true or false")]
    EnabledNotBoolean { plugin: String },
    #[error(
        "`plugins.{plugin}` is always on and cannot be turned off; remove its `enabled = false`"
    )]
    RequiredPluginOff { plugin: String },
    #[error("`plugins.{plugin}` settings are invalid")]
    PluginSettings {
        plugin: String,
        #[source]
        source: SettingsError,
    },
    #[error("`plugins.{plugin}` cannot be represented as plugin settings")]
    PluginSettingsShape {
        plugin: String,
        #[source]
        source: serde_json::Error,
    },
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PhoenixConfig {
    pub executable: Option<PathBuf>,
    pub install_roots: Option<Vec<PathBuf>>,
    pub args: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct InjectConfig {
    pub enabled: bool,
}

impl Default for InjectConfig {
    fn default() -> Self {
        Self { enabled: true }
    }
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct UpdateConfig {
    pub automatic: bool,
}

impl Default for UpdateConfig {
    fn default() -> Self {
        Self { automatic: true }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub version: i64,
    pub phoenix: PhoenixConfig,
    pub inject: InjectConfig,
    pub update: UpdateConfig,
    pub surface: SurfaceOverrides,
    pub plugins: BTreeMap<String, toml::Table>,
}

impl Config {
    pub fn load(path: &Path) -> Result<Self, ConfigError> {
        match fs::read_to_string(path) {
            Ok(text) => Self::parse(path, &text),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Self {
                version: CURRENT_VERSION,
                ..Self::default()
            }),
            Err(source) => Err(ConfigError::Read {
                path: path.to_owned(),
                source,
            }),
        }
    }

    pub fn parse(path: &Path, text: &str) -> Result<Self, ConfigError> {
        let parse_error = |source| ConfigError::Parse {
            path: path.to_owned(),
            source: Box::new(source),
        };

        let mut document: toml_edit::DocumentMut =
            text.parse().map_err(|source| ConfigError::Syntax {
                path: path.to_owned(),
                source: Box::new(source),
            })?;

        let found = document
            .get(VERSION_KEY)
            .and_then(toml_edit::Item::as_integer)
            .unwrap_or(CURRENT_VERSION);

        if found > CURRENT_VERSION {
            return Err(ConfigError::UnsupportedVersion {
                path: path.to_owned(),
                found,
                supported: CURRENT_VERSION,
            });
        }

        if !migrate(document.as_table_mut(), found) {
            return Err(ConfigError::InvalidVersion {
                path: path.to_owned(),
                found,
            });
        }

        document.insert(VERSION_KEY, toml_edit::value(CURRENT_VERSION));

        toml::from_str(&document.to_string()).map_err(parse_error)
    }

    pub fn is_enabled(&self, plugin: &dyn Plugin) -> Result<bool, ConfigError> {
        let meta = plugin.meta();

        match self
            .plugins
            .get(meta.id)
            .and_then(|table| table.get(ENABLED_KEY))
        {
            None => Ok(meta.enabled_by_default || meta.required),

            Some(toml::Value::Boolean(false)) if meta.required => {
                Err(ConfigError::RequiredPluginOff {
                    plugin: meta.id.to_owned(),
                })
            }

            Some(toml::Value::Boolean(enabled)) => Ok(*enabled),
            Some(_) => Err(ConfigError::EnabledNotBoolean {
                plugin: meta.id.to_owned(),
            }),
        }
    }

    pub fn settings_for(&self, plugin: &dyn Plugin) -> Result<PluginSettings, ConfigError> {
        let meta = plugin.meta();

        let mut table = self.plugins.get(meta.id).cloned().unwrap_or_default();

        table.remove(ENABLED_KEY);

        let raw = match serde_json::to_value(table).map_err(|source| {
            ConfigError::PluginSettingsShape {
                plugin: meta.id.to_owned(),
                source,
            }
        })? {
            serde_json::Value::Object(raw) => raw,
            _ => serde_json::Map::new(),
        };

        PluginSettings::resolve(meta.settings, &raw).map_err(|source| ConfigError::PluginSettings {
            plugin: meta.id.to_owned(),
            source,
        })
    }

    pub fn hosted_plugins(
        &self,
        available: Vec<Box<dyn Plugin>>,
    ) -> Result<Vec<HostedPlugin>, ConfigError> {
        for id in self.plugins.keys() {
            if !available.iter().any(|plugin| plugin.meta().id == id) {
                warn!(plugin = %id, "config mentions a plugin this build does not have; ignoring it");
            }
        }

        let mut hosted = Vec::with_capacity(available.len());

        for plugin in available {
            let enabled = self.is_enabled(plugin.as_ref())?;
            let settings = match self.settings_for(plugin.as_ref()) {
                Ok(settings) => settings,

                Err(error) if !enabled => {
                    warn!(plugin = plugin.meta().id, error = %error, "a turned-off plugin has invalid settings; it starts with its defaults if turned on");
                    PluginSettings::defaults(plugin.meta().settings)
                }

                Err(error) => return Err(error),
            };

            hosted.push(HostedPlugin {
                plugin,
                settings,
                enabled,
            });
        }

        Ok(hosted)
    }
}

#[cfg(test)]
mod tests {
    use vibecord_surface::Surface;

    use super::*;

    fn parse(text: &str) -> Result<Config, ConfigError> {
        Config::parse(Path::new("config.toml"), text)
    }

    fn enabled(config: &Config) -> Result<Vec<HostedPlugin>, ConfigError> {
        Ok(config
            .hosted_plugins(vibecord_plugins::builtin(&Surface::default()))?
            .into_iter()
            .filter(|hosted| hosted.enabled)
            .collect())
    }

    fn ids(enabled: &[HostedPlugin]) -> Vec<&'static str> {
        enabled
            .iter()
            .map(|plugin| plugin.plugin.meta().id)
            .collect()
    }

    #[test]
    fn empty_config_enables_default_plugins() {
        let config = parse("").unwrap();
        let enabled = enabled(&config).unwrap();

        assert_eq!(config.version, CURRENT_VERSION);
        assert!(config.inject.enabled);
        assert!(config.update.automatic);
        assert_eq!(
            ids(&enabled),
            vec![
                "no-track",
                "hide-client-mods",
                "message-logger",
                "clear-urls",
                "view-raw",
                "unit-converter",
                "media-links",
                "fix-discord",
                "code-block-button"
            ]
        );
    }

    #[test]
    fn version_one_splits_message_loggers_own_message_switch() {
        let config = parse(
            r#"
            version = 1

            [plugins.message-logger]
            ignore_self = false
            "#,
        )
        .unwrap();
        let logger = &config.plugins["message-logger"];

        assert_eq!(config.version, CURRENT_VERSION);
        assert!(logger.get("ignore_self").is_none());
        assert_eq!(logger["ignore_own_edits"], toml::Value::Boolean(false));
        assert_eq!(logger["ignore_own_deletes"], toml::Value::Boolean(false));

        let untouched = parse(
            "version = 1\n[plugins.message-logger]\nignore_own_edits = true\nignore_self = false\n",
        )
        .unwrap();

        assert_eq!(
            untouched.plugins["message-logger"]["ignore_own_edits"],
            toml::Value::Boolean(true)
        );
        assert!(enabled(&config).is_ok());
    }

    #[test]
    fn version_two_moves_last_fm_rich_presence_to_music_rich_presence() {
        let config = parse(
            r#"
            version = 2

            [plugins.last-fm-rich-presence]
            enabled = true
            username = "listener"
            api_key = "k3y"
            "#,
        )
        .unwrap();
        let music = &config.plugins["music-rich-presence"];

        assert_eq!(config.version, CURRENT_VERSION);
        assert!(!config.plugins.contains_key("last-fm-rich-presence"));
        assert_eq!(music["username"], toml::Value::String("listener".into()));
        assert_eq!(music["enabled"], toml::Value::Boolean(true));
        assert!(enabled(&config).is_ok());

        let both = parse(
            "version = 2\n[plugins.last-fm-rich-presence]\nusername = \"old\"\n[plugins.music-rich-presence]\nusername = \"new\"\n",
        )
        .unwrap();

        assert_eq!(
            both.plugins["music-rich-presence"]["username"],
            toml::Value::String("new".into())
        );
    }

    #[test]
    fn version_five_moves_hide_open_dm_bubble_to_fix_discord() {
        let config = parse(
            r#"
            version = 5

            [plugins.hide-open-dm-bubble]
            enabled = false
            "#,
        )
        .unwrap();

        assert_eq!(config.version, CURRENT_VERSION);
        assert!(!config.plugins.contains_key("hide-open-dm-bubble"));
        assert_eq!(
            config.plugins["fix-discord"]["enabled"],
            toml::Value::Boolean(false)
        );
        assert!(!ids(&enabled(&config).unwrap()).contains(&"fix-discord"));
    }

    #[test]
    fn version_four_drops_the_tables_of_removed_plugins() {
        let config = parse(
            r#"
            version = 4

            [plugins.platform-spoof]
            enabled = true
            platform = "ios"

            [plugins.clear-urls]
            enabled = false
            "#,
        )
        .unwrap();

        assert_eq!(config.version, CURRENT_VERSION);
        assert!(!config.plugins.contains_key("platform-spoof"));
        assert!(config.plugins.contains_key("clear-urls"));
        assert!(!ids(&enabled(&config).unwrap()).contains(&"clear-urls"));
    }

    #[test]
    fn version_six_drops_a_search_address_that_cannot_work() {
        let config = parse(
            r#"
            version = 6

            [plugins.replace-google-search]
            enabled = true
            engine = "custom"
            custom_url = "javascript:%s"

            [plugins.questify]
            hide_orbs = true
            auto_complete_quest_combinations = "4:WATCH_VIDEO"
            "#,
        )
        .unwrap();

        let ids = ids(&enabled(&config).unwrap());

        assert_eq!(config.version, CURRENT_VERSION);
        assert!(!config.plugins["replace-google-search"].contains_key("custom_url"));
        assert!(ids.contains(&"replace-google-search"));
        assert_eq!(
            config.plugins["questify"]["hidden_rewards"],
            toml::Value::Array(vec![toml::Value::String("orbs".into())])
        );
    }

    #[test]
    fn version_seven_switch_groups_load_as_lists() {
        let config = parse(
            r#"
            version = 7

            [plugins.reverse-image-search]
            enabled = true
            bing = true

            [plugins.platform-indicators]
            enabled = true
            messages = false

            [plugins.ignore-activities]
            enabled = true
            hide_playing = true

            [plugins.relationship-notifier]
            enabled = true
            friend_requests = false

            [plugins.auto-dnd-while-playing]
            enabled = true
            exclude_invisible = true

            [plugins.music-rich-presence]
            enabled = true
            listening = false
            "#,
        )
        .unwrap();

        let ids = ids(&enabled(&config).unwrap());

        assert_eq!(config.version, CURRENT_VERSION);
        assert!(
            [
                "reverse-image-search",
                "platform-indicators",
                "ignore-activities",
                "relationship-notifier",
                "auto-dnd-while-playing",
                "music-rich-presence",
            ]
            .iter()
            .all(|id| ids.contains(id))
        );
        assert_eq!(
            config.plugins["music-rich-presence"]["activity_type"],
            toml::Value::String("playing".into())
        );
        assert_eq!(
            config.plugins["ignore-activities"]["hidden_kinds"],
            toml::Value::Array(vec![toml::Value::String("playing".into())])
        );
    }

    #[test]
    fn version_three_drops_the_switches_of_plugins_made_required() {
        let config = parse(
            r#"
            version = 3

            [plugins.no-track]
            enabled = false
            block_crash_reports = false

            [plugins.hide-client-mods]
            enabled = false

            [plugins.clear-urls]
            enabled = false
            "#,
        )
        .unwrap();

        let ids = ids(&enabled(&config).unwrap());

        assert_eq!(config.version, CURRENT_VERSION);
        assert!(!config.plugins["no-track"].contains_key("enabled"));
        assert_eq!(
            config.plugins["no-track"]["block_crash_reports"],
            toml::Value::Boolean(false)
        );
        assert!(ids.contains(&"no-track"));
        assert!(ids.contains(&"hide-client-mods"));
        assert!(!ids.contains(&"clear-urls"));
    }

    #[test]
    fn a_required_plugin_cannot_be_turned_off() {
        let off = parse("version = 4\n[plugins.no-track]\nenabled = false\n").unwrap();
        let on = parse("version = 4\n[plugins.no-track]\nenabled = true\n").unwrap();

        assert!(matches!(
            enabled(&off),
            Err(ConfigError::RequiredPluginOff { plugin }) if plugin == "no-track"
        ));
        assert!(ids(&enabled(&on).unwrap()).contains(&"no-track"));
    }

    #[test]
    fn injection_can_be_turned_off() {
        assert!(parse("[inject]\n").unwrap().inject.enabled);
        assert!(!parse("[inject]\nenabled = false\n").unwrap().inject.enabled);
    }

    #[test]
    fn plugin_tables_toggle_and_configure() {
        let config = parse(
            r#"
            version = 1

            [plugins.message-logger]
            enabled = false

            [plugins.fake-nitro]
            enabled = true
            emoji_size = 96

            [plugins.retired-plugin]
            enabled = true
            "#,
        )
        .unwrap();

        let enabled = enabled(&config).unwrap();

        assert_eq!(
            ids(&enabled),
            vec![
                "no-track",
                "hide-client-mods",
                "clear-urls",
                "fake-nitro",
                "view-raw",
                "unit-converter",
                "media-links",
                "fix-discord",
                "code-block-button"
            ]
        );
        assert_eq!(enabled[3].settings.integer("emoji_size"), 96);
    }

    #[test]
    fn invalid_plugin_settings_are_reported_with_the_plugin() {
        let config = parse("[plugins.fake-nitro]\nenabled = true\nemoji_size = 4\n").unwrap();

        assert!(matches!(
            enabled(&config),
            Err(ConfigError::PluginSettings { plugin, .. }) if plugin == "fake-nitro"
        ));

        let config = parse("[plugins.no-track]\nenabled = \"yes\"\n").unwrap();

        assert!(matches!(
            enabled(&config),
            Err(ConfigError::EnabledNotBoolean { plugin }) if plugin == "no-track"
        ));
    }

    #[test]
    fn turned_off_plugins_with_bad_settings_fall_back_to_defaults() {
        let config = parse("[plugins.fake-nitro]\nemoji_size = 4\n").unwrap();

        let hosted = config
            .hosted_plugins(vibecord_plugins::builtin(&Surface::default()))
            .unwrap();
        let fake_nitro = hosted
            .iter()
            .find(|hosted| hosted.plugin.meta().id == "fake-nitro")
            .unwrap();

        assert!(!fake_nitro.enabled);
        assert_eq!(fake_nitro.settings.integer("emoji_size"), 48);
    }

    #[test]
    fn rejects_future_and_invalid_versions() {
        assert!(matches!(
            parse("version = 99"),
            Err(ConfigError::UnsupportedVersion { found: 99, .. })
        ));
        assert!(matches!(
            parse("version = 0"),
            Err(ConfigError::InvalidVersion { found: 0, .. })
        ));
    }

    #[test]
    fn surface_and_phoenix_sections_parse() {
        let config = parse(
            r#"
            [phoenix]
            executable = "/opt/phoenix/Discord"
            args = ["--verbose"]

            [surface]
            extra_intercept_hosts = ["canary.discord.com"]
            "#,
        )
        .unwrap();

        assert_eq!(
            config.phoenix.executable,
            Some(PathBuf::from("/opt/phoenix/Discord"))
        );
        assert_eq!(
            config.surface.extra_intercept_hosts,
            vec!["canary.discord.com".to_owned()]
        );
        assert!(parse("[phoenix]\nexecutible = \"/x\"\n").is_err());
    }
}
