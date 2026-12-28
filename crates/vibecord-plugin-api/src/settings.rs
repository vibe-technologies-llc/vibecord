use std::{collections::BTreeMap, fmt};

use serde_json::{Map, Value};

pub type Options = &'static [(&'static str, &'static str)];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Condition {
    On(&'static str),
    Off(&'static str),
    Is(&'static str, &'static str),
    IsNot(&'static str, &'static str),
}

impl Condition {
    pub fn key(&self) -> &'static str {
        match *self {
            Self::On(key) | Self::Off(key) | Self::Is(key, _) | Self::IsNot(key, _) => key,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextRule {
    Any,
    UrlTemplate { placeholder: &'static str },
    ServerAddress,
}

const LOOPBACK_NAMES: &[&str] = &["localhost", "127.0.0.1", "[::1]"];

pub fn is_loopback_http(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("http://") else {
        return false;
    };

    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let name = match authority.rsplit_once(':') {
        Some((name, port)) if !port.contains(']') => name,
        _ => authority,
    };

    LOOPBACK_NAMES
        .iter()
        .any(|known| name.eq_ignore_ascii_case(known))
}

impl TextRule {
    pub fn accepts(&self, text: &str) -> bool {
        match *self {
            Self::Any => true,

            Self::UrlTemplate { placeholder } => {
                text.is_empty()
                    || ((text.starts_with("https://") || text.starts_with("http://"))
                        && text.contains(placeholder))
            }

            Self::ServerAddress => {
                let text = text.trim();

                text.is_empty()
                    || text
                        .strip_prefix("https://")
                        .is_some_and(|rest| !rest.is_empty())
                    || is_loopback_http(text)
            }
        }
    }
}

impl fmt::Display for TextRule {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Any => formatter.write_str("any text"),

            Self::UrlTemplate { placeholder } => {
                write!(formatter, "an http(s) address holding `{placeholder}`")
            }

            Self::ServerAddress => formatter.write_str(
                "an https:// address, or an http:// one on this machine only, \
                 since the token would cross the network unencrypted",
            ),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Editor {
    Toggle,
    Select,
    Typed,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SettingKind {
    Bool {
        default: bool,
    },
    Integer {
        default: i64,
        min: i64,
        max: i64,
    },
    Text {
        default: &'static str,
        rule: TextRule,
    },
    Choice {
        default: &'static str,
        options: Options,
    },
    List {
        default: &'static [&'static str],
        options: Options,
    },
}

impl SettingKind {
    pub fn default_value(&self) -> SettingValue {
        match *self {
            Self::Bool { default } => SettingValue::Bool(default),
            Self::Integer { default, .. } => SettingValue::Integer(default),

            Self::Text { default, .. } | Self::Choice { default, .. } => {
                SettingValue::Text(default.to_owned())
            }

            Self::List { default, .. } => {
                SettingValue::List(default.iter().map(|item| (*item).to_owned()).collect())
            }
        }
    }

    pub fn editor(&self) -> Editor {
        match self {
            Self::Bool { .. } => Editor::Toggle,
            Self::Choice { .. } | Self::List { .. } => Editor::Select,
            Self::Integer { .. } | Self::Text { .. } => Editor::Typed,
        }
    }

    pub fn options(&self) -> Options {
        match *self {
            Self::Choice { options, .. } | Self::List { options, .. } => options,
            _ => &[],
        }
    }

    pub fn describe(&self) -> String {
        match *self {
            Self::Bool { .. } => "bool".to_owned(),
            Self::Integer { min, max, .. } => format!("integer {min}..={max}"),
            Self::Text { .. } => "text".to_owned(),
            Self::Choice { options, .. } => format!("one of {:?}", values(options)),
            Self::List { options, .. } => format!("any of {:?}", values(options)),
        }
    }

    fn type_name(&self) -> &'static str {
        match self {
            Self::Bool { .. } => "boolean",
            Self::Integer { .. } => "integer",
            Self::Text { .. } => "string",
            Self::Choice { .. } => "one of the listed choices",
            Self::List { .. } => "list of the listed choices",
        }
    }
}

fn values(options: Options) -> Vec<&'static str> {
    options.iter().map(|(value, _)| *value).collect()
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SettingSpec {
    pub key: &'static str,
    pub description: &'static str,
    pub kind: SettingKind,
    pub requires: &'static [Condition],
    pub secret: bool,
}

impl SettingSpec {
    const fn new(key: &'static str, description: &'static str, kind: SettingKind) -> Self {
        Self {
            key,
            description,
            kind,
            requires: &[],
            secret: false,
        }
    }

    pub const fn bool(key: &'static str, description: &'static str, default: bool) -> Self {
        Self::new(key, description, SettingKind::Bool { default })
    }

    pub const fn integer(
        key: &'static str,
        description: &'static str,
        default: i64,
        min: i64,
        max: i64,
    ) -> Self {
        Self::new(key, description, SettingKind::Integer { default, min, max })
    }

    pub const fn text(key: &'static str, description: &'static str, default: &'static str) -> Self {
        Self::new(
            key,
            description,
            SettingKind::Text {
                default,
                rule: TextRule::Any,
            },
        )
    }

    pub const fn choice(
        key: &'static str,
        description: &'static str,
        default: &'static str,
        options: Options,
    ) -> Self {
        Self::new(key, description, SettingKind::Choice { default, options })
    }

    pub const fn list(
        key: &'static str,
        description: &'static str,
        default: &'static [&'static str],
        options: Options,
    ) -> Self {
        Self::new(key, description, SettingKind::List { default, options })
    }

    pub const fn requires(mut self, conditions: &'static [Condition]) -> Self {
        self.requires = conditions;
        self
    }

    pub const fn secret(mut self) -> Self {
        self.secret = true;
        self
    }

    pub const fn accepting(mut self, accepted: TextRule) -> Self {
        if let SettingKind::Text { rule, .. } = &mut self.kind {
            *rule = accepted;
        }

        self
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SettingValue {
    Bool(bool),
    Integer(i64),
    Text(String),
    List(Vec<String>),
}

impl SettingValue {
    pub fn to_json(&self) -> Value {
        match self {
            Self::Bool(value) => Value::Bool(*value),
            Self::Integer(value) => Value::from(*value),
            Self::Text(value) => Value::String(value.clone()),
            Self::List(items) => Value::Array(items.iter().cloned().map(Value::String).collect()),
        }
    }
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum SettingsError {
    #[error("unknown setting `{key}`")]
    UnknownSetting { key: String },
    #[error("setting `{key}` must be a {expected}")]
    WrongType { key: String, expected: &'static str },
    #[error("setting `{key}` is {value}, outside {min}..={max}")]
    OutOfRange {
        key: String,
        value: i64,
        min: i64,
        max: i64,
    },
    #[error("setting `{key}` is `{value}`, expected one of {allowed:?}")]
    InvalidChoice {
        key: String,
        value: String,
        allowed: Vec<&'static str>,
    },
    #[error("setting `{key}` is `{value}`, expected {rule}")]
    Rejected {
        key: String,
        value: String,
        rule: TextRule,
    },
}

impl SettingsError {
    pub fn key(&self) -> &str {
        match self {
            Self::UnknownSetting { key }
            | Self::WrongType { key, .. }
            | Self::OutOfRange { key, .. }
            | Self::InvalidChoice { key, .. }
            | Self::Rejected { key, .. } => key,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct PluginSettings {
    specs: &'static [SettingSpec],
    values: BTreeMap<&'static str, SettingValue>,
}

impl PluginSettings {
    pub fn defaults(specs: &'static [SettingSpec]) -> Self {
        Self {
            specs,
            values: specs
                .iter()
                .map(|spec| (spec.key, spec.kind.default_value()))
                .collect(),
        }
    }

    pub fn resolve(
        specs: &'static [SettingSpec],
        raw: &Map<String, Value>,
    ) -> Result<Self, SettingsError> {
        if let Some(unknown) = raw
            .keys()
            .find(|key| !specs.iter().any(|spec| spec.key == key.as_str()))
        {
            return Err(SettingsError::UnknownSetting {
                key: unknown.clone(),
            });
        }

        let mut settings = Self::defaults(specs);

        for spec in specs {
            if let Some(value) = raw.get(spec.key) {
                settings
                    .values
                    .insert(spec.key, Self::validate(spec, value)?);
            }
        }

        Ok(settings)
    }

    pub fn update(&mut self, key: &str, value: &Value) -> Result<SettingValue, SettingsError> {
        let spec = self
            .spec(key)
            .ok_or_else(|| SettingsError::UnknownSetting {
                key: key.to_owned(),
            })?;

        let validated = Self::validate(spec, value)?;

        self.values.insert(spec.key, validated.clone());

        Ok(validated)
    }

    pub fn validate(spec: &SettingSpec, value: &Value) -> Result<SettingValue, SettingsError> {
        let wrong_type = || SettingsError::WrongType {
            key: spec.key.to_owned(),
            expected: spec.kind.type_name(),
        };
        let invalid_choice = |choice: &str, options: Options| SettingsError::InvalidChoice {
            key: spec.key.to_owned(),
            value: choice.to_owned(),
            allowed: values(options),
        };

        match spec.kind {
            SettingKind::Bool { .. } => value
                .as_bool()
                .map(SettingValue::Bool)
                .ok_or_else(wrong_type),

            SettingKind::Integer { min, max, .. } => {
                let number = value.as_i64().ok_or_else(wrong_type)?;

                if !(min..=max).contains(&number) {
                    return Err(SettingsError::OutOfRange {
                        key: spec.key.to_owned(),
                        value: number,
                        min,
                        max,
                    });
                }

                Ok(SettingValue::Integer(number))
            }

            SettingKind::Text { rule, .. } => {
                let text = value.as_str().ok_or_else(wrong_type)?;

                if !rule.accepts(text) {
                    return Err(SettingsError::Rejected {
                        key: spec.key.to_owned(),
                        value: text.to_owned(),
                        rule,
                    });
                }

                Ok(SettingValue::Text(text.to_owned()))
            }

            SettingKind::Choice { options, .. } => {
                let choice = value.as_str().ok_or_else(wrong_type)?;

                if !options.iter().any(|(option, _)| *option == choice) {
                    return Err(invalid_choice(choice, options));
                }

                Ok(SettingValue::Text(choice.to_owned()))
            }

            SettingKind::List { options, .. } => {
                let items = value.as_array().ok_or_else(wrong_type)?;
                let mut chosen = Vec::with_capacity(items.len());

                for item in items {
                    let item = item.as_str().ok_or_else(wrong_type)?;

                    if !options.iter().any(|(option, _)| *option == item) {
                        return Err(invalid_choice(item, options));
                    }

                    chosen.push(item);
                }

                Ok(SettingValue::List(
                    options
                        .iter()
                        .filter(|(option, _)| chosen.contains(option))
                        .map(|(option, _)| (*option).to_owned())
                        .collect(),
                ))
            }
        }
    }

    fn spec(&self, key: &str) -> Option<&'static SettingSpec> {
        self.specs.iter().find(|spec| spec.key == key)
    }

    pub fn get(&self, key: &str) -> Option<&SettingValue> {
        self.values.get(key)
    }

    pub fn shown(&self, key: &str) -> bool {
        self.spec(key).is_none_or(|spec| {
            spec.requires
                .iter()
                .all(|condition| self.condition_holds(condition))
        })
    }

    fn condition_holds(&self, condition: &Condition) -> bool {
        match *condition {
            Condition::On(key) => self.bool(key),
            Condition::Off(key) => !self.bool(key),
            Condition::Is(key, value) => self.shown(key) && self.text(key) == value,
            Condition::IsNot(key, value) => !(self.shown(key) && self.text(key) == value),
        }
    }

    pub fn bool(&self, key: &str) -> bool {
        match self.values.get(key) {
            Some(SettingValue::Bool(value)) => *value && self.shown(key),
            other => panic!("plugin read undeclared boolean setting `{key}`: {other:?}"),
        }
    }

    pub fn integer(&self, key: &str) -> i64 {
        match self.values.get(key) {
            Some(SettingValue::Integer(value)) => *value,
            other => panic!("plugin read undeclared integer setting `{key}`: {other:?}"),
        }
    }

    pub fn text(&self, key: &str) -> &str {
        match self.values.get(key) {
            Some(SettingValue::Text(value)) => value,
            other => panic!("plugin read undeclared text setting `{key}`: {other:?}"),
        }
    }

    pub fn address(&self, key: &str) -> &str {
        let written = self.text(key).trim();

        if !written.is_empty() {
            return written;
        }

        match self.spec(key).map(|spec| &spec.kind) {
            Some(SettingKind::Text { default, .. }) => default.trim(),
            _ => written,
        }
    }

    pub fn choice_index(&self, key: &str) -> usize {
        let chosen = self.text(key);

        self.spec(key)
            .and_then(|spec| {
                spec.kind
                    .options()
                    .iter()
                    .position(|(option, _)| *option == chosen)
            })
            .unwrap_or_else(|| panic!("plugin read `{key}` as a choice, which it is not"))
    }

    pub fn list(&self, key: &str) -> &[String] {
        match self.values.get(key) {
            Some(SettingValue::List(items)) if self.shown(key) => items,
            Some(SettingValue::List(_)) => &[],
            other => panic!("plugin read undeclared list setting `{key}`: {other:?}"),
        }
    }

    pub fn contains(&self, key: &str, option: &str) -> bool {
        self.list(key).iter().any(|item| item == option)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    const SPECS: &[SettingSpec] = &[
        SettingSpec::bool("enabled_thing", "", true),
        SettingSpec::integer("size", "", 10, 1, 100),
        SettingSpec::choice("mode", "", "a", &[("a", "A"), ("b", "B")]),
        SettingSpec::list(
            "kinds",
            "",
            &["x", "z"],
            &[("x", "X"), ("y", "Y"), ("z", "Z")],
        )
        .requires(&[Condition::On("enabled_thing")]),
        SettingSpec::bool("detail", "", true)
            .requires(&[Condition::On("enabled_thing"), Condition::Is("mode", "a")]),
        SettingSpec::text("template", "", "")
            .accepting(TextRule::UrlTemplate { placeholder: "%s" }),
        SettingSpec::text("service", "", "https://service.example"),
    ];

    fn raw(value: Value) -> Map<String, Value> {
        value.as_object().cloned().unwrap()
    }

    #[test]
    fn an_emptied_address_reads_as_its_default() {
        let emptied = PluginSettings::resolve(SPECS, &raw(json!({ "service": "  " }))).unwrap();
        let written =
            PluginSettings::resolve(SPECS, &raw(json!({ "service": " https://mine.example " })))
                .unwrap();

        assert_eq!(emptied.address("service"), "https://service.example");
        assert_eq!(written.address("service"), "https://mine.example");
    }

    #[test]
    fn missing_values_take_defaults() {
        let settings = PluginSettings::resolve(SPECS, &Map::new()).unwrap();

        assert!(settings.bool("enabled_thing"));
        assert_eq!(settings.integer("size"), 10);
        assert_eq!(settings.text("mode"), "a");
        assert_eq!(settings.choice_index("mode"), 0);
        assert_eq!(settings.list("kinds"), ["x", "z"]);
    }

    #[test]
    fn provided_values_override_defaults() {
        let settings = PluginSettings::resolve(
            SPECS,
            &raw(json!({ "size": 50, "mode": "b", "kinds": ["z", "y", "z"] })),
        )
        .unwrap();

        assert_eq!(settings.integer("size"), 50);
        assert_eq!(settings.choice_index("mode"), 1);
        assert_eq!(settings.list("kinds"), ["y", "z"]);
        assert!(settings.contains("kinds", "y"));
        assert!(!settings.contains("kinds", "x"));
    }

    #[test]
    fn a_setting_whose_conditions_fail_reads_as_off() {
        let off = PluginSettings::resolve(SPECS, &raw(json!({ "enabled_thing": false }))).unwrap();
        let other_mode = PluginSettings::resolve(SPECS, &raw(json!({ "mode": "b" }))).unwrap();

        assert!(!off.shown("kinds"));
        assert!(off.list("kinds").is_empty());
        assert!(!off.bool("detail"));
        assert_eq!(off.get("detail"), Some(&SettingValue::Bool(true)));
        assert!(other_mode.shown("kinds"));
        assert!(!other_mode.shown("detail"));
        assert!(!other_mode.bool("detail"));
    }

    #[test]
    fn update_validates_and_replaces_one_value() {
        let mut settings = PluginSettings::defaults(SPECS);

        assert_eq!(
            settings.update("size", &json!(42)),
            Ok(SettingValue::Integer(42))
        );
        assert_eq!(settings.integer("size"), 42);
        assert!(matches!(
            settings.update("size", &json!(0)),
            Err(SettingsError::OutOfRange { value: 0, .. })
        ));
        assert_eq!(settings.integer("size"), 42);
        assert!(matches!(
            settings.update("nope", &json!(true)),
            Err(SettingsError::UnknownSetting { .. })
        ));
        assert_eq!(
            settings.update("kinds", &json!(["y"])),
            Ok(SettingValue::List(vec!["y".into()]))
        );
    }

    #[test]
    fn rejects_invalid_values() {
        assert_eq!(
            PluginSettings::resolve(SPECS, &raw(json!({ "sise": 5 }))),
            Err(SettingsError::UnknownSetting { key: "sise".into() })
        );
        assert_eq!(
            PluginSettings::resolve(SPECS, &raw(json!({ "size": "5" }))),
            Err(SettingsError::WrongType {
                key: "size".into(),
                expected: "integer"
            })
        );
        assert_eq!(
            PluginSettings::resolve(SPECS, &raw(json!({ "size": 500 }))),
            Err(SettingsError::OutOfRange {
                key: "size".into(),
                value: 500,
                min: 1,
                max: 100
            })
        );
        assert_eq!(
            PluginSettings::resolve(SPECS, &raw(json!({ "mode": "c" }))),
            Err(SettingsError::InvalidChoice {
                key: "mode".into(),
                value: "c".into(),
                allowed: vec!["a", "b"]
            })
        );
        assert_eq!(
            PluginSettings::resolve(SPECS, &raw(json!({ "kinds": ["x", "w"] }))),
            Err(SettingsError::InvalidChoice {
                key: "kinds".into(),
                value: "w".into(),
                allowed: vec!["x", "y", "z"]
            })
        );
        assert!(matches!(
            PluginSettings::resolve(SPECS, &raw(json!({ "kinds": "x,y" }))),
            Err(SettingsError::WrongType { .. })
        ));
        assert!(matches!(
            PluginSettings::resolve(SPECS, &raw(json!({ "template": "https://e.org/" }))),
            Err(SettingsError::Rejected { .. })
        ));
        assert!(
            PluginSettings::resolve(SPECS, &raw(json!({ "template": "https://e.org/?q=%s" })))
                .is_ok()
        );
    }
}
