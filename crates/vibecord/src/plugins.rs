use std::{
    fmt::Write,
    path::{Path, PathBuf},
};

use clap::Subcommand;
use serde_json::Value;
#[cfg(unix)]
use vibecord_control::{Client, ClientError, Refusal, Request, Response, Saved};
use vibecord_plugin_api::{
    Plugin, PluginMeta, PluginSettings, SettingKind, SettingSpec, SettingValue, SettingsError,
};
use vibecord_proxy::SettingsChange;
use vibecord_surface::Surface;

use crate::{
    config::{Config, ConfigError},
    paths::Paths,
    settings_file::{ConfigFileSettings, SaveError},
};

#[cfg(unix)]
const CONTROL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);
const SUGGESTIONS: usize = 3;
const NEXT_LAUNCH: &str = "It applies at the next launch.";
#[cfg(unix)]
const LOGIN_NOTE: &str =
    "It acts on traffic from now; what the client only receives at login needs a Discord restart.";

#[derive(Debug, Subcommand)]
pub enum Action {
    #[command(about = "Turn a plugin on")]
    Enable { id: String },
    #[command(about = "Turn a plugin off")]
    Disable { id: String },
    #[command(about = "Change one setting of a plugin")]
    Set {
        id: String,
        key: String,
        #[arg(
            allow_hyphen_values = true,
            help = "true/false/on/off, a number, text, a choice, or a comma-separated list"
        )]
        value: String,
    },
    #[command(about = "Put one setting of a plugin back to its default")]
    Reset { id: String, key: String },
}

#[derive(Clone, Debug, Default)]
pub struct Selection {
    pub ids: Vec<String>,
    pub only_enabled: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum PluginsError {
    #[error("there is no plugin `{id}`; the closest are {}", closest.join(", "))]
    UnknownPlugin {
        id: String,
        closest: Vec<&'static str>,
    },
    #[error("`{plugin}` has no setting `{key}`; {}", available(keys))]
    UnknownSetting {
        plugin: &'static str,
        key: String,
        keys: Vec<&'static str>,
    },
    #[error("`{plugin}` is required and always on, so it cannot be turned off")]
    Required { plugin: &'static str },
    #[error("`{key}` takes true, false, on or off")]
    NotABool { key: &'static str },
    #[error("`{key}` takes a whole number in {min}..={max}")]
    NotAnInteger {
        key: &'static str,
        min: i64,
        max: i64,
    },
    #[error("the value is not one the setting takes")]
    Invalid(#[source] SettingsError),
    #[error("the value is not one `{key}` takes")]
    InvalidSecret { key: &'static str },
    #[error(transparent)]
    Config(#[from] ConfigError),
    #[error(transparent)]
    Save(#[from] SaveError),
    #[cfg(unix)]
    #[error("talking to the running vibecord failed")]
    Control(#[from] ClientError),
    #[cfg(unix)]
    #[error("the running vibecord refused the value of `{key}`: {detail}")]
    RunningRefusedValue { key: String, detail: String },
    #[cfg(unix)]
    #[error("the running vibecord refused the change: {refusal:?}")]
    RunningRefused { refusal: Refusal },
    #[cfg(unix)]
    #[error("the running vibecord answered a change with {response}")]
    UnexpectedAnswer { response: &'static str },
}

fn available(keys: &[&str]) -> String {
    if keys.is_empty() {
        "it has no settings".to_owned()
    } else {
        format!("it has {}", keys.join(", "))
    }
}

fn distance(left: &str, right: &str) -> usize {
    let right: Vec<char> = right.chars().collect();
    let mut row: Vec<usize> = (0..=right.len()).collect();

    for (index, expected) in left.chars().enumerate() {
        let mut diagonal = row[0];

        row[0] = index + 1;

        for (column, found) in right.iter().enumerate() {
            let substituted = diagonal + usize::from(expected != *found);

            diagonal = row[column + 1];
            row[column + 1] = substituted.min(diagonal + 1).min(row[column] + 1);
        }
    }

    row[right.len()]
}

pub fn unknown_plugin(id: &str, known: impl Iterator<Item = &'static str>) -> PluginsError {
    let wanted = id.to_lowercase();
    let mut ranked: Vec<&'static str> = known.collect();

    ranked.sort_by_key(|known| {
        let related = !wanted.is_empty() && (known.contains(&wanted) || wanted.contains(known));

        (!related, distance(&wanted, known))
    });
    ranked.truncate(SUGGESTIONS);

    PluginsError::UnknownPlugin {
        id: id.to_owned(),
        closest: ranked,
    }
}

fn written(value: &SettingValue) -> String {
    match value {
        SettingValue::Bool(flag) => flag.to_string(),
        SettingValue::Integer(number) => number.to_string(),
        SettingValue::Text(text) => format!("{text:?}"),
        SettingValue::List(items) => format!("{:?}", items.join(",")),
    }
}

fn shown_value(spec: &SettingSpec, value: &SettingValue) -> String {
    if !spec.secret {
        return written(value);
    }

    match value {
        SettingValue::Text(text) if text.is_empty() => "empty".to_owned(),
        _ => "set".to_owned(),
    }
}

fn option_named(spec: &SettingSpec, typed: &str) -> String {
    let options = spec.kind.options();
    let lowered = typed.to_lowercase();

    options
        .iter()
        .find(|(value, _)| *value == typed)
        .or_else(|| {
            options.iter().find(|(value, label)| {
                value.to_lowercase() == lowered || label.to_lowercase() == lowered
            })
        })
        .map_or_else(|| typed.to_owned(), |(value, _)| (*value).to_owned())
}

fn parse_value(spec: &SettingSpec, typed: &str) -> Result<SettingValue, PluginsError> {
    let value = match spec.kind {
        SettingKind::Bool { .. } => match typed.to_lowercase().as_str() {
            "true" | "on" => Value::Bool(true),
            "false" | "off" => Value::Bool(false),
            _ => return Err(PluginsError::NotABool { key: spec.key }),
        },

        SettingKind::Integer { min, max, .. } => {
            typed.trim().parse::<i64>().map(Value::from).map_err(|_| {
                PluginsError::NotAnInteger {
                    key: spec.key,
                    min,
                    max,
                }
            })?
        }

        SettingKind::Text { .. } => Value::from(typed),
        SettingKind::Choice { .. } => Value::from(option_named(spec, typed)),

        SettingKind::List { .. } => typed
            .split(',')
            .map(str::trim)
            .filter(|item| !item.is_empty())
            .map(|item| option_named(spec, item))
            .collect::<Vec<_>>()
            .into(),
    };

    PluginSettings::validate(spec, &value).map_err(|error| {
        if spec.secret {
            PluginsError::InvalidSecret { key: spec.key }
        } else {
            PluginsError::Invalid(error)
        }
    })
}

pub fn list(config_file: &Path, selection: &Selection) -> Result<String, PluginsError> {
    let config = Config::load(config_file)?;
    let surface = Surface::from_overrides(&config.surface).unwrap_or_default();
    let plugins = vibecord_plugins::builtin(&surface);

    if let Some(id) = selection
        .ids
        .iter()
        .find(|id| !plugins.iter().any(|plugin| plugin.meta().id == *id))
    {
        return Err(unknown_plugin(
            id,
            plugins.iter().map(|plugin| plugin.meta().id),
        ));
    }

    let mut output = String::new();

    for plugin in &plugins {
        let meta = plugin.meta();
        let selected = selection.ids.is_empty() || selection.ids.iter().any(|id| id == meta.id);

        if !selected {
            continue;
        }

        let enabled = config.is_enabled(plugin.as_ref())?;

        if selection.only_enabled && !enabled {
            continue;
        }

        describe_plugin(&mut output, &config, plugin.as_ref(), enabled)?;
    }

    if selection.ids.is_empty() {
        let _ = writeln!(
            output,
            "\nChange these with `vibecord plugins enable|disable|set|reset`, with /vibecord inside Discord, or in {}",
            config_file.display()
        );
    }

    Ok(output)
}

fn describe_plugin(
    output: &mut String,
    config: &Config,
    plugin: &dyn Plugin,
    enabled: bool,
) -> Result<(), PluginsError> {
    let meta = plugin.meta();
    let state = if enabled { "on " } else { "off" };

    let _ = writeln!(output, "[{state}] {} ({})", meta.name, meta.id);
    let _ = writeln!(output, "      {}", meta.description);

    let settings = match config.settings_for(plugin) {
        Ok(settings) => settings,

        Err(error) if !enabled => {
            let _ = writeln!(
                output,
                "      invalid settings in the config; turned on, it starts with the defaults below ({})",
                crate::launch::report_chain(&error)
            );
            PluginSettings::defaults(meta.settings)
        }

        Err(error) => return Err(error.into()),
    };

    for spec in meta.settings {
        describe_setting(output, spec, &settings);
    }

    for command in meta.message_commands {
        let _ = writeln!(
            output,
            "      Apps ▸ {}: {}",
            command.name, command.description
        );
    }

    for command in meta.chat_commands {
        let _ = writeln!(output, "      /{}: {}", command.name, command.description);
    }

    Ok(())
}

fn describe_setting(output: &mut String, spec: &SettingSpec, settings: &PluginSettings) {
    let default = spec.kind.default_value();
    let value = settings.get(spec.key).unwrap_or(&default);

    let changed = if spec.secret || *value == default {
        String::new()
    } else {
        format!(" (default: {})", written(&default))
    };
    let unused = if settings.shown(spec.key) {
        ""
    } else {
        " (not used with the other settings)"
    };

    let _ = writeln!(
        output,
        "      {} = {}{changed}{unused}: {}; {}",
        spec.key,
        shown_value(spec, value),
        spec.kind.describe(),
        spec.description
    );
}

#[derive(Clone, Debug)]
pub struct Target {
    pub config_file: PathBuf,
    #[cfg(unix)]
    pub control_socket: PathBuf,
}

enum Edit {
    Enabled(bool),
    Set(&'static SettingSpec, SettingValue),
    Reset(&'static SettingSpec),
}

impl Target {
    pub fn of(paths: &Paths) -> Self {
        Self {
            config_file: paths.config_file.clone(),
            #[cfg(unix)]
            control_socket: paths.control_socket.clone(),
        }
    }

    pub fn change(&self, action: &Action) -> Result<String, PluginsError> {
        let plugins = vibecord_plugins::builtin(&Surface::default());
        let id = match action {
            Action::Enable { id }
            | Action::Disable { id }
            | Action::Set { id, .. }
            | Action::Reset { id, .. } => id,
        };

        let meta = plugins
            .iter()
            .map(|plugin| plugin.meta())
            .find(|meta| meta.id == id)
            .ok_or_else(|| unknown_plugin(id, plugins.iter().map(|plugin| plugin.meta().id)))?;

        let edit = match action {
            Action::Enable { .. } => Edit::Enabled(true),

            Action::Disable { .. } if meta.required => {
                return Err(PluginsError::Required { plugin: meta.id });
            }

            Action::Disable { .. } => Edit::Enabled(false),

            Action::Set { key, value, .. } => {
                let spec = setting(meta, key)?;

                Edit::Set(spec, parse_value(spec, value)?)
            }

            Action::Reset { key, .. } => Edit::Reset(setting(meta, key)?),
        };

        #[cfg(unix)]
        if let Ok(client) = Client::connect(&self.control_socket, CONTROL_TIMEOUT) {
            return self.change_running(client, meta, &edit);
        }

        self.change_file(meta, &edit)
    }

    fn change_file(&self, meta: &PluginMeta, edit: &Edit) -> Result<String, PluginsError> {
        let file = ConfigFileSettings::new(self.config_file.clone());
        let plugin = meta.id;

        let done = match edit {
            Edit::Enabled(enabled) => {
                file.apply(SettingsChange::Enabled {
                    plugin,
                    enabled: *enabled,
                })?;

                switched(meta, *enabled)
            }

            Edit::Set(spec, value) => {
                file.apply(SettingsChange::Value {
                    plugin,
                    key: spec.key,
                    value,
                })?;

                now_is(meta, spec, value)
            }

            Edit::Reset(spec) => {
                if !file.remove(plugin, spec.key)? {
                    return Ok(format!(
                        "{}: {} is not set in {}, so it already has its default.\n",
                        meta.name,
                        spec.key,
                        self.config_file.display()
                    ));
                }

                now_is(meta, spec, &spec.kind.default_value())
            }
        };

        Ok(format!(
            "{done}\nSaved to {}. {NEXT_LAUNCH}\n",
            self.config_file.display()
        ))
    }

    #[cfg(unix)]
    fn change_running(
        &self,
        mut client: Client,
        meta: &PluginMeta,
        edit: &Edit,
    ) -> Result<String, PluginsError> {
        let plugin = meta.id.to_owned();

        let (request, done) = match edit {
            Edit::Enabled(enabled) => (
                Request::SetEnabled {
                    plugin,
                    enabled: *enabled,
                },
                switched(meta, *enabled),
            ),

            Edit::Set(spec, value) => (
                Request::SetValue {
                    plugin,
                    key: spec.key.to_owned(),
                    value: value.to_json(),
                },
                now_is(meta, spec, value),
            ),

            Edit::Reset(spec) => {
                let default = spec.kind.default_value();

                (
                    Request::SetValue {
                        plugin,
                        key: spec.key.to_owned(),
                        value: default.to_json(),
                    },
                    now_is(meta, spec, &default),
                )
            }
        };

        let saved = match client.send(&request)? {
            Response::Changed { saved, .. } => saved,

            Response::Refused {
                refusal: Refusal::InvalidValue { key, detail, .. },
            } => {
                let secret = meta
                    .settings
                    .iter()
                    .any(|spec| spec.key == key && spec.secret);
                let detail = if secret {
                    "the value is withheld".to_owned()
                } else {
                    detail
                };

                return Err(PluginsError::RunningRefusedValue { key, detail });
            }

            Response::Refused { refusal } => return Err(PluginsError::RunningRefused { refusal }),

            other => {
                return Err(PluginsError::UnexpectedAnswer {
                    response: other.name(),
                });
            }
        };

        let outcome = match saved {
            Saved::ToConfig => {
                if let Edit::Reset(spec) = edit {
                    ConfigFileSettings::new(self.config_file.clone()).remove(meta.id, spec.key)?;
                }

                "Applied to the running vibecord and saved.".to_owned()
            }

            Saved::SessionOnly { detail } => format!(
                "Applied to the running vibecord for this session only; saving failed: {detail}"
            ),
        };
        let note = match edit {
            Edit::Enabled(true) => format!("{LOGIN_NOTE}\n"),
            _ => String::new(),
        };

        Ok(format!("{done}\n{outcome}\n{note}"))
    }
}

fn setting(meta: &PluginMeta, key: &str) -> Result<&'static SettingSpec, PluginsError> {
    let specs: &'static [SettingSpec] = meta.settings;

    specs
        .iter()
        .find(|spec| spec.key == key)
        .ok_or_else(|| PluginsError::UnknownSetting {
            plugin: meta.id,
            key: key.to_owned(),
            keys: specs.iter().map(|spec| spec.key).collect(),
        })
}

fn switched(meta: &PluginMeta, enabled: bool) -> String {
    let state = if enabled { "on" } else { "off" };

    format!("{}: turned {state}.", meta.name)
}

fn now_is(meta: &PluginMeta, spec: &SettingSpec, value: &SettingValue) -> String {
    format!("{}: {} = {}", meta.name, spec.key, shown_value(spec, value))
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::config::CURRENT_VERSION;

    struct Scratch {
        directory: PathBuf,
    }

    impl Scratch {
        fn new(name: &str) -> Self {
            let directory = std::env::temp_dir()
                .join(format!("vibecord-plugins-{name}-{}", std::process::id()));

            fs::create_dir_all(&directory).unwrap();

            Self { directory }
        }

        fn target(&self) -> Target {
            Target {
                config_file: self.directory.join("config.toml"),
                #[cfg(unix)]
                control_socket: self.directory.join("control.sock"),
            }
        }

        fn write(&self, body: &str) {
            fs::write(
                self.target().config_file,
                format!("version = {CURRENT_VERSION}\n{body}"),
            )
            .unwrap();
        }

        fn read(&self) -> String {
            fs::read_to_string(self.target().config_file).unwrap()
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.directory);
        }
    }

    fn set(id: &str, key: &str, value: &str) -> Action {
        Action::Set {
            id: id.to_owned(),
            key: key.to_owned(),
            value: value.to_owned(),
        }
    }

    fn reset(id: &str, key: &str) -> Action {
        Action::Reset {
            id: id.to_owned(),
            key: key.to_owned(),
        }
    }

    fn only(ids: &[&str]) -> Selection {
        Selection {
            ids: ids.iter().map(|id| (*id).to_owned()).collect(),
            only_enabled: false,
        }
    }

    const SPECS: &[SettingSpec] = &[
        SettingSpec::bool("flag", "", false),
        SettingSpec::integer("size", "", 5, 1, 9),
        SettingSpec::choice("mode", "", "a", &[("a", "First"), ("b", "Second")]),
        SettingSpec::list("kinds", "", &[], &[("x", "Ex"), ("y", "Why")]),
        SettingSpec::choice("token", "", "a", &[("a", "A")]).secret(),
    ];

    #[test]
    fn typed_values_are_read_by_kind() {
        let parsed = |index: usize, typed: &str| parse_value(&SPECS[index], typed);

        assert_eq!(parsed(0, "ON").unwrap(), SettingValue::Bool(true));
        assert_eq!(parsed(0, "false").unwrap(), SettingValue::Bool(false));
        assert_eq!(parsed(1, "7").unwrap(), SettingValue::Integer(7));
        assert_eq!(parsed(2, "second").unwrap(), SettingValue::Text("b".into()));
        assert_eq!(
            parsed(3, "why, X").unwrap(),
            SettingValue::List(vec!["x".into(), "y".into()])
        );
        assert_eq!(parsed(3, "").unwrap(), SettingValue::List(Vec::new()));
        assert!(matches!(
            parsed(0, "yes"),
            Err(PluginsError::NotABool { .. })
        ));
        assert!(matches!(
            parsed(1, "many"),
            Err(PluginsError::NotAnInteger { min: 1, max: 9, .. })
        ));
        assert!(matches!(
            parsed(1, "10"),
            Err(PluginsError::Invalid(SettingsError::OutOfRange { .. }))
        ));
        assert!(matches!(
            parsed(2, "third"),
            Err(PluginsError::Invalid(SettingsError::InvalidChoice { .. }))
        ));
        assert!(matches!(
            parsed(4, "hunter2"),
            Err(PluginsError::InvalidSecret { key: "token" })
        ));
    }

    #[test]
    fn no_plugin_is_named_like_a_verb() {
        let command = <Action as Subcommand>::augment_subcommands(clap::Command::new("plugins"));
        let mut verbs: Vec<&str> = command
            .get_subcommands()
            .map(clap::Command::get_name)
            .collect();

        verbs.push("help");

        for plugin in vibecord_plugins::builtin(&Surface::default()) {
            assert!(!verbs.contains(&plugin.meta().id));
        }
    }

    #[test]
    fn a_listing_shows_the_values_in_use_for_the_plugins_asked_for() {
        let scratch = Scratch::new("list");

        scratch.write("[plugins.message-logger]\ncache_size = 900\n");

        let output = list(&scratch.target().config_file, &only(&["message-logger"])).unwrap();

        assert!(output.starts_with("[on ] "));
        assert!(output.contains("cache_size = 900 (default: "));
        assert_eq!(output.matches("\n[").count(), 0);
    }

    #[test]
    fn a_listing_can_be_limited_to_plugins_that_are_on() {
        let scratch = Scratch::new("enabled");

        scratch.write("[plugins.message-logger]\nenabled = false\n");

        let selection = Selection {
            ids: Vec::new(),
            only_enabled: true,
        };
        let output = list(&scratch.target().config_file, &selection).unwrap();

        assert!(output.contains("(clear-urls)"));
        assert!(!output.contains("(message-logger)"));
        assert!(!output.contains("[off]"));
    }

    #[test]
    fn a_secret_is_only_said_to_be_set_or_empty() {
        let scratch = Scratch::new("secret");
        let selection = only(&["music-rich-presence"]);
        let config_file = scratch.target().config_file;

        let empty = list(&config_file, &selection).unwrap();
        let changed = scratch
            .target()
            .change(&set("music-rich-presence", "api_key", "s3cr3t"))
            .unwrap();
        let filled = list(&config_file, &selection).unwrap();

        assert!(empty.contains("api_key = empty"));
        assert!(filled.contains("api_key = set"));
        assert!(!filled.contains("s3cr3t"));
        assert!(!changed.contains("s3cr3t"));
        assert!(scratch.read().contains("api_key = \"s3cr3t\""));
    }

    #[test]
    fn an_unknown_id_or_key_names_what_exists() {
        let scratch = Scratch::new("unknown");
        let target = scratch.target();

        let listed = list(&target.config_file, &only(&["message-loger"]));
        let changed = target.change(&set("message-logger", "size", "1"));

        assert!(matches!(
            listed,
            Err(PluginsError::UnknownPlugin { closest, .. }) if closest[0] == "message-logger"
        ));
        assert!(matches!(
            changed,
            Err(PluginsError::UnknownSetting { keys, .. }) if keys.contains(&"cache_size")
        ));
        assert!(!target.config_file.exists());
    }

    #[test]
    fn changes_to_the_file_keep_comments_and_reset_removes_the_key() {
        let scratch = Scratch::new("file");
        let target = scratch.target();

        scratch.write("# mine\n[plugins.message-logger]\nlog_edits = true # keep\n");

        target
            .change(&Action::Disable {
                id: "message-logger".to_owned(),
            })
            .unwrap();
        target
            .change(&set("message-logger", "cache_size", "900"))
            .unwrap();

        let written_text = scratch.read();

        target
            .change(&reset("message-logger", "cache_size"))
            .unwrap();

        let again = target
            .change(&reset("message-logger", "cache_size"))
            .unwrap();

        assert!(written_text.contains("cache_size = 900"));
        assert!(written_text.contains("enabled = false"));
        assert!(scratch.read().contains("# mine\n"));
        assert!(scratch.read().contains("# keep\n"));
        assert!(!scratch.read().contains("cache_size"));
        assert!(again.contains("already has its default"));
    }

    #[test]
    fn a_required_plugin_and_a_wrong_value_are_refused_without_writing() {
        let scratch = Scratch::new("refused");
        let target = scratch.target();

        let required = target.change(&Action::Disable {
            id: "no-track".to_owned(),
        });
        let range = target.change(&set("message-logger", "cache_size", "-1"));

        assert!(matches!(
            required,
            Err(PluginsError::Required { plugin: "no-track" })
        ));
        assert!(matches!(
            range,
            Err(PluginsError::Invalid(SettingsError::OutOfRange { .. }))
        ));
        assert!(!target.config_file.exists());
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    async fn a_running_vibecord_takes_the_change_and_saves_it() {
        use std::sync::Arc;

        use vibecord_proxy::{
            About, CertificateAuthority, HostedPlugin, NoSync, NoUpdates, PluginHost, Proxy,
            Resolver, Upstream,
        };

        let scratch = Scratch::new("running");
        let target = scratch.target();

        scratch.write("# mine\n");

        let surface = Surface::default();
        let authority = CertificateAuthority::ephemeral(surface.certificate_domains()).unwrap();
        let hosted = vibecord_plugins::builtin(&surface)
            .into_iter()
            .map(|plugin| HostedPlugin {
                settings: PluginSettings::defaults(plugin.meta().settings),
                enabled: false,
                plugin,
            })
            .collect();

        let proxy = Proxy::bind(
            "127.0.0.1:0".parse().unwrap(),
            authority,
            Upstream::public(Resolver::System),
            PluginHost::new(hosted),
            Box::new(ConfigFileSettings::new(target.config_file.clone())),
            surface,
        )
        .await
        .unwrap();
        let about = About {
            version: "1".to_owned(),
            inject: true,
            config_file: target.config_file.clone(),
            data_dir: scratch.directory.clone(),
            sync: Arc::new(NoSync),
        };

        let control = proxy
            .bind_control(&target.control_socket, about, Arc::new(NoUpdates))
            .unwrap();

        tokio::spawn(control.run());

        tokio::task::spawn_blocking(move || {
            let enabled = target
                .change(&Action::Enable {
                    id: "message-logger".to_owned(),
                })
                .unwrap();

            target
                .change(&set("message-logger", "cache_size", "900"))
                .unwrap();

            let listed = list(&target.config_file, &only(&["message-logger"])).unwrap();

            target
                .change(&reset("message-logger", "cache_size"))
                .unwrap();

            let mut client = Client::connect(&target.control_socket, CONTROL_TIMEOUT).unwrap();

            let plugins = client.plugins().unwrap();
            let logger = plugins
                .iter()
                .find(|plugin| plugin.id == "message-logger")
                .unwrap();
            let cache = logger
                .settings
                .iter()
                .find(|setting| setting.key == "cache_size")
                .unwrap();
            let file = fs::read_to_string(&target.config_file).unwrap();

            assert!(enabled.contains("Applied to the running vibecord and saved."));
            assert!(listed.contains("cache_size = 900"));
            assert!(logger.enabled);
            assert_ne!(cache.value, Value::from(900));
            assert!(file.contains("# mine\n"));
            assert!(file.contains("enabled = true"));
            assert!(!file.contains("cache_size"));
        })
        .await
        .unwrap();
    }
}
