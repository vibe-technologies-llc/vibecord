use std::collections::BTreeMap;

use serde_json::{Map, Value};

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
    },
    Choice {
        default: &'static str,
        options: &'static [&'static str],
    },
    MultiChoice {
        default: &'static str,
        options: &'static [(&'static str, &'static str)],
    },
}

impl SettingKind {
    fn default_value(&self) -> SettingValue {
        match *self {
            Self::Bool { default } => SettingValue::Bool(default),
            Self::Integer { default, .. } => SettingValue::Integer(default),
            Self::Text { default }
            | Self::Choice { default, .. }
            | Self::MultiChoice { default, .. } => SettingValue::Text(default.to_owned()),
        }
    }

    fn type_name(&self) -> &'static str {
        match self {
            Self::Bool { .. } => "boolean",
            Self::Integer { .. } => "integer",
            Self::Text { .. } => "string",
            Self::Choice { .. } => "one of the listed choices",
            Self::MultiChoice { .. } => "a comma-separated list of choices",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SettingSpec {
    pub key: &'static str,
    pub description: &'static str,
    pub kind: SettingKind,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SettingValue {
    Bool(bool),
    Integer(i64),
    Text(String),
}

impl SettingValue {
    pub fn to_json(&self) -> Value {
        match self {
            Self::Bool(value) => Value::Bool(*value),
            Self::Integer(value) => Value::from(*value),
            Self::Text(value) => Value::String(value.clone()),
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
    #[error("setting `{key}` is `{value}`, expected one of {options:?}")]
    InvalidChoice {
        key: String,
        value: String,
        options: &'static [&'static str],
    },
}

impl SettingsError {
    pub fn key(&self) -> &str {
        match self {
            Self::UnknownSetting { key }
            | Self::WrongType { key, .. }
            | Self::OutOfRange { key, .. }
            | Self::InvalidChoice { key, .. } => key,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct PluginSettings {
    values: BTreeMap<&'static str, SettingValue>,
}

impl PluginSettings {
    pub fn defaults(specs: &'static [SettingSpec]) -> Self {
        Self {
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

    pub fn update(
        &mut self,
        specs: &'static [SettingSpec],
        key: &str,
        value: &Value,
    ) -> Result<SettingValue, SettingsError> {
        let spec = specs.iter().find(|spec| spec.key == key).ok_or_else(|| {
            SettingsError::UnknownSetting {
                key: key.to_owned(),
            }
        })?;

        let validated = Self::validate(spec, value)?;

        self.values.insert(spec.key, validated.clone());

        Ok(validated)
    }

    fn validate(spec: &SettingSpec, value: &Value) -> Result<SettingValue, SettingsError> {
        let wrong_type = || SettingsError::WrongType {
            key: spec.key.to_owned(),
            expected: spec.kind.type_name(),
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
            SettingKind::Text { .. } => value
                .as_str()
                .map(|text| SettingValue::Text(text.to_owned()))
                .ok_or_else(wrong_type),
            SettingKind::Choice { options, .. } => {
                let choice = value.as_str().ok_or_else(wrong_type)?;

                if !options.contains(&choice) {
                    return Err(SettingsError::InvalidChoice {
                        key: spec.key.to_owned(),
                        value: choice.to_owned(),
                        options,
                    });
                }

                Ok(SettingValue::Text(choice.to_owned()))
            }
            SettingKind::MultiChoice { .. } => value
                .as_str()
                .map(|text| SettingValue::Text(text.to_owned()))
                .ok_or_else(wrong_type),
        }
    }

    pub fn get(&self, key: &str) -> Option<&SettingValue> {
        self.values.get(key)
    }

    pub fn bool(&self, key: &str) -> bool {
        match self.values.get(key) {
            Some(SettingValue::Bool(value)) => *value,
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
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    const SPECS: &[SettingSpec] = &[
        SettingSpec {
            key: "enabled_thing",
            description: "",
            kind: SettingKind::Bool { default: true },
        },
        SettingSpec {
            key: "size",
            description: "",
            kind: SettingKind::Integer {
                default: 10,
                min: 1,
                max: 100,
            },
        },
        SettingSpec {
            key: "mode",
            description: "",
            kind: SettingKind::Choice {
                default: "a",
                options: &["a", "b"],
            },
        },
    ];

    fn raw(value: Value) -> Map<String, Value> {
        value.as_object().cloned().unwrap()
    }

    #[test]
    fn missing_values_take_defaults() {
        let settings = PluginSettings::resolve(SPECS, &Map::new()).unwrap();

        assert!(settings.bool("enabled_thing"));
        assert_eq!(settings.integer("size"), 10);
        assert_eq!(settings.text("mode"), "a");
    }

    #[test]
    fn provided_values_override_defaults() {
        let settings = PluginSettings::resolve(
            SPECS,
            &raw(json!({ "size": 50, "mode": "b", "enabled_thing": false })),
        )
        .unwrap();

        assert!(!settings.bool("enabled_thing"));
        assert_eq!(settings.integer("size"), 50);
        assert_eq!(settings.text("mode"), "b");
    }

    #[test]
    fn update_validates_and_replaces_one_value() {
        let mut settings = PluginSettings::defaults(SPECS);

        assert_eq!(
            settings.update(SPECS, "size", &json!(42)),
            Ok(SettingValue::Integer(42))
        );
        assert_eq!(settings.integer("size"), 42);
        assert!(matches!(
            settings.update(SPECS, "size", &json!(0)),
            Err(SettingsError::OutOfRange { value: 0, .. })
        ));
        assert_eq!(settings.integer("size"), 42);
        assert!(matches!(
            settings.update(SPECS, "nope", &json!(true)),
            Err(SettingsError::UnknownSetting { .. })
        ));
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
                options: &["a", "b"]
            })
        );
    }
}
