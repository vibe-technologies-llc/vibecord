use std::{fs, io, path::Path};

use serde::{Deserialize, Serialize};

pub const STATUS_PATH_ENV: &str = "VIBECORD_INJECT_STATUS";

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "kebab-case")]
pub enum HookState {
    Installed,
    NotFound,
    Ambiguous,
    Unmet { needs: Vec<String> },
    VerifyFailed,
    Errored,
    Panicked,
    Unknown,
}

impl HookState {
    pub fn is_installed(&self) -> bool {
        matches!(self, Self::Installed)
    }

    fn read(name: Option<&str>, needs: Vec<String>) -> Self {
        match name {
            Some("installed") => Self::Installed,
            Some("not-found") => Self::NotFound,
            Some("ambiguous") => Self::Ambiguous,
            Some("unmet") => Self::Unmet { needs },
            Some("verify-failed") => Self::VerifyFailed,
            Some("errored") => Self::Errored,
            Some("panicked") => Self::Panicked,
            _ => Self::Unknown,
        }
    }
}

#[derive(Deserialize)]
struct WrittenReport {
    id: String,
    #[serde(default)]
    summary: String,
    #[serde(default)]
    state: Option<String>,
    #[serde(default)]
    needs: Vec<String>,
    #[serde(default)]
    detail: String,
    #[serde(default)]
    missing: Vec<String>,
}

impl From<WrittenReport> for HookReport {
    fn from(written: WrittenReport) -> Self {
        Self {
            id: written.id,
            summary: written.summary,
            state: HookState::read(written.state.as_deref(), written.needs),
            detail: written.detail,
            missing: written.missing,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(from = "WrittenReport")]
pub struct HookReport {
    pub id: String,
    pub summary: String,
    #[serde(flatten)]
    pub state: HookState,
    pub detail: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub missing: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct InjectReport {
    pub image: String,
    pub executable_bytes: usize,
    pub hooks: Vec<HookReport>,
}

impl InjectReport {
    pub fn engine_failure(detail: impl Into<String>) -> Self {
        Self {
            image: detail.into(),
            executable_bytes: 0,
            hooks: Vec::new(),
        }
    }

    pub fn installed(&self) -> usize {
        self.hooks
            .iter()
            .filter(|hook| hook.state.is_installed())
            .count()
    }

    pub fn load(path: &Path) -> Result<Self, io::Error> {
        let text = fs::read_to_string(path)?;
        serde_json::from_str(&text).map_err(io::Error::other)
    }

    pub fn write(&self, path: &Path) -> Result<(), io::Error> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }

        let text = serde_json::to_string_pretty(self).map_err(io::Error::other)?;
        fs::write(path, text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_state_reads_back_as_it_was_written() {
        let states = [
            HookState::Installed,
            HookState::NotFound,
            HookState::Ambiguous,
            HookState::Unmet {
                needs: vec!["open-place".into()],
            },
            HookState::VerifyFailed,
            HookState::Errored,
            HookState::Panicked,
            HookState::Unknown,
        ];

        for state in states {
            let report = HookReport {
                id: "a".into(),
                summary: "b".into(),
                state,
                detail: "c".into(),
                missing: Vec::new(),
            };

            let json = serde_json::to_string(&report).unwrap();

            assert_eq!(
                serde_json::from_str::<HookReport>(&json).unwrap(),
                report,
                "{json}"
            );
        }
    }

    #[test]
    fn another_build_s_report_still_reads() {
        let json = r#"{"image":"/opt/discord-phoenix","executable_bytes":1,"hooks":[
            {"id":"old","summary":"s","state":"not-found","detail":"d"},
            {"id":"newer","summary":"s","state":"retired","reason":"r","detail":"d"},
            {"id":"bare","summary":"s","detail":"d"}
        ]}"#;

        let report: InjectReport = serde_json::from_str(json).unwrap();
        let states: Vec<&HookState> = report.hooks.iter().map(|hook| &hook.state).collect();

        assert_eq!(
            states,
            [
                &HookState::NotFound,
                &HookState::Unknown,
                &HookState::Unknown
            ]
        );
        assert_eq!(report.installed(), 0);
    }

    #[test]
    fn report_round_trips_through_json() {
        let report = InjectReport {
            image: "/opt/phoenix/bin/discord-phoenix".into(),
            executable_bytes: 1024,
            hooks: vec![
                HookReport {
                    id: "context-menu".into(),
                    summary: "add entries to message context menus".into(),
                    state: HookState::Installed,
                    detail: "hooked at 0x1234".into(),
                    missing: Vec::new(),
                },
                HookReport {
                    id: "settings-entry".into(),
                    summary: "add a vibecord settings page".into(),
                    state: HookState::NotFound,
                    detail: "pattern did not match".into(),
                    missing: vec!["settings title (settings_page.rs:1)".into()],
                },
            ],
        };

        let json = serde_json::to_string(&report).unwrap();
        let parsed: InjectReport = serde_json::from_str(&json).unwrap();

        assert_eq!(parsed, report);
        assert_eq!(parsed.installed(), 1);
        assert!(json.contains("\"state\":\"installed\""));
    }
}
