use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const SOCKET_ENV: &str = "VIBECORD_CONTROL_SOCKET";
pub const MAX_LINE: usize = 64 * 1024;
pub const MAX_RESPONSE: usize = 4 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Request {
    List,
    SetEnabled {
        plugin: String,
        enabled: bool,
    },
    SetValue {
        plugin: String,
        key: String,
        value: Value,
    },
    OpenLink {
        url: String,
    },
    About,
    SetInject {
        enabled: bool,
    },
    SetAutomaticUpdates {
        enabled: bool,
    },
    Update,
    Query {
        plugin: String,
        question: String,
    },
    Act {
        plugin: String,
        action: String,
    },
    MenuEntries {
        message: u64,
    },
    Control {
        plugin: String,
        control: String,
        #[serde(default)]
        input: Value,
    },
    RunMessageCommand {
        plugin: String,
        command: String,
        guild: Option<u64>,
        channel: u64,
        message: u64,
    },
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum Response {
    Plugins { plugins: Vec<PluginView> },
    Changed { plugin: PluginView, saved: Saved },
    Link { url: String },
    About { about: AboutView },
    Injected { about: AboutView, saved: Saved },
    UpdatesSet { about: AboutView, saved: Saved },
    Answer { answer: Value },
    Entries { entries: Vec<MenuEntry> },
    Started,
    Refused { refusal: Refusal },
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct MenuEntry {
    pub plugin: String,
    pub command: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<MenuIcon>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MenuIcon {
    Edit,
    Delete,
    Translate,
    Hide,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct AboutView {
    pub version: String,
    pub inject: bool,
    pub config_file: PathBuf,
    pub data_dir: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub update: Option<UpdateView>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct UpdateView {
    pub automatic: bool,
    pub stage: UpdateStage,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(tag = "stage", rename_all = "snake_case")]
pub enum UpdateStage {
    #[default]
    Unchecked,
    BuiltByHand,
    Checking,
    Current,
    Available {
        commit: String,
        summary: String,
    },
    Building {
        commit: String,
    },
    Ready {
        commit: String,
    },
    Failed {
        detail: String,
    },
}

impl UpdateStage {
    pub fn is_busy(&self) -> bool {
        matches!(self, Self::Checking | Self::Building { .. })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Saved {
    ToConfig,
    SessionOnly { detail: String },
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(tag = "reason", rename_all = "snake_case")]
pub enum Refusal {
    UnknownPlugin {
        plugin: String,
    },
    RequiredPlugin {
        plugin: String,
    },
    InvalidValue {
        plugin: String,
        key: String,
        detail: String,
    },
    MalformedRequest {
        detail: String,
    },
    RequestTooLong {
        limit: usize,
    },
    UnknownCommand {
        plugin: String,
        command: String,
    },
    PluginOff {
        plugin: String,
    },
    UnknownControl {
        plugin: String,
        control: String,
    },
    InvalidControlInput {
        plugin: String,
        control: String,
    },
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub struct PluginView {
    pub id: String,
    pub name: String,
    pub description: String,
    pub enabled: bool,
    #[serde(default)]
    pub required: bool,
    pub faulted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fault: Option<FaultView>,
    pub settings: Vec<SettingView>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct FaultView {
    pub hook: String,
    pub message: String,
    pub can_restart: bool,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub struct SettingView {
    pub key: String,
    pub description: String,
    pub kind: SettingKindView,
    pub value: Value,
    #[serde(default = "shown_by_default")]
    pub shown: bool,
}

fn shown_by_default() -> bool {
    true
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct ChoiceOption {
    pub value: String,
    pub label: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SettingKindView {
    Bool {
        #[serde(default)]
        default: bool,
    },
    Integer {
        min: i64,
        max: i64,
        default: i64,
    },
    Text {
        #[serde(default)]
        default: String,
    },
    Choice {
        #[serde(default)]
        default: String,
        options: Vec<ChoiceOption>,
    },
    List {
        #[serde(default)]
        default: Vec<String>,
        options: Vec<ChoiceOption>,
    },
}

pub fn setting_label(key: &str) -> String {
    let spaced = key.replace(['_', '-'], " ");
    let mut characters = spaced.chars();

    match characters.next() {
        Some(first) => first.to_uppercase().chain(characters).collect(),
        None => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn requests_are_tagged_by_operation() {
        let request = Request::SetValue {
            plugin: "clear-urls".to_owned(),
            key: "extra".to_owned(),
            value: json!("utm_x"),
        };

        let encoded = serde_json::to_value(&request).unwrap();

        assert_eq!(
            encoded,
            json!({ "op": "set_value", "plugin": "clear-urls", "key": "extra", "value": "utm_x" })
        );
        assert_eq!(serde_json::from_value::<Request>(encoded).unwrap(), request);
        assert_eq!(
            serde_json::from_str::<Request>(r#"{"op":"list"}"#).unwrap(),
            Request::List
        );
        assert_eq!(
            serde_json::from_str::<Request>(
                r#"{"op":"query","plugin":"call-timer","question":"call"}"#
            )
            .unwrap(),
            Request::Query {
                plugin: "call-timer".to_owned(),
                question: "call".to_owned()
            }
        );
        assert_eq!(
            serde_json::from_str::<Request>(r#"{"op":"open_link","url":"https://a.example/"}"#)
                .unwrap(),
            Request::OpenLink {
                url: "https://a.example/".to_owned()
            }
        );
    }

    #[test]
    fn a_control_names_its_plugin_and_carries_any_input() {
        let request = Request::Control {
            plugin: "anonymise-file-names".to_owned(),
            control: "file".to_owned(),
            input: json!({ "filename": "a.png", "file_size": 3, "anonymise": false }),
        };

        let encoded = serde_json::to_value(&request).unwrap();
        let bare: Request =
            serde_json::from_str(r#"{"op":"control","plugin":"p","control":"c"}"#).unwrap();
        let refusal = Refusal::UnknownControl {
            plugin: "p".to_owned(),
            control: "c".to_owned(),
        };

        assert_eq!(encoded["op"], json!("control"));
        assert_eq!(encoded["input"]["file_size"], json!(3));
        assert_eq!(serde_json::from_value::<Request>(encoded).unwrap(), request);
        assert_eq!(
            bare,
            Request::Control {
                plugin: "p".to_owned(),
                control: "c".to_owned(),
                input: Value::Null,
            }
        );
        assert_eq!(
            serde_json::to_value(&refusal).unwrap(),
            json!({ "reason": "unknown_control", "plugin": "p", "control": "c" })
        );
    }

    #[test]
    fn a_text_kind_carries_its_default_and_reads_without_one() {
        let kind = SettingKindView::Text {
            default: "en".to_owned(),
        };

        let encoded = serde_json::to_value(&kind).unwrap();

        assert_eq!(encoded, json!({ "type": "text", "default": "en" }));
        assert_eq!(
            serde_json::from_value::<SettingKindView>(json!({ "type": "text" })).unwrap(),
            SettingKindView::Text {
                default: String::new()
            }
        );
    }

    #[test]
    fn responses_round_trip() {
        let response = Response::Changed {
            plugin: PluginView {
                id: "silent-typing".to_owned(),
                name: "Silent Typing".to_owned(),
                description: "Hides typing".to_owned(),
                enabled: true,
                required: false,
                faulted: false,
                fault: None,
                settings: vec![SettingView {
                    key: "mode".to_owned(),
                    description: "How".to_owned(),
                    kind: SettingKindView::Choice {
                        default: "a".to_owned(),
                        options: ["a", "b"]
                            .map(|value| ChoiceOption {
                                value: value.to_owned(),
                                label: value.to_uppercase(),
                            })
                            .to_vec(),
                    },
                    value: json!("a"),
                    shown: true,
                }],
            },
            saved: Saved::SessionOnly {
                detail: "read-only".to_owned(),
            },
        };

        let encoded = serde_json::to_string(&response).unwrap();

        assert_eq!(
            serde_json::from_str::<Response>(&encoded).unwrap(),
            response
        );
        assert!(encoded.contains(r#""result":"changed""#));
        assert!(encoded.contains(r#""state":"session_only""#));
    }

    #[test]
    fn setting_keys_read_as_sentence_case_labels() {
        assert_eq!(setting_label("log_deletes"), "Log deletes");
        assert_eq!(setting_label("deleted-style"), "Deleted style");
        assert_eq!(setting_label(""), "");
    }
}
