use std::{
    fmt,
    time::{SystemTime, UNIX_EPOCH},
};

use http::{Method, header};
use serde::{Deserialize, Serialize};
use vibecord_sync::{HttpsClient, Incoming, Outgoing};

use crate::UpdateError;

pub const REPOSITORY: &str = "vibe-technologies-llc/vibecord";

const COMMIT_LENGTH: usize = 40;
const SHORT_LENGTH: usize = 7;
const LOOKUPS_LEFT: &str = "x-ratelimit-remaining";
const LOOKUPS_RESET_AT: &str = "x-ratelimit-reset";
const LONGEST_LIMIT_MINUTES: u64 = 61;

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(try_from = "String", into = "String")]
pub struct Commit(String);

impl Commit {
    pub fn parse(text: &str) -> Result<Self, UpdateError> {
        let text = text.trim().to_ascii_lowercase();

        if text.len() == COMMIT_LENGTH && text.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            Ok(Self(text))
        } else {
            Err(UpdateError::InvalidCommit { text })
        }
    }

    pub fn in_version(version: &str) -> Option<Self> {
        Self::parse(version.trim().rsplit_once('+')?.1).ok()
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn short(&self) -> &str {
        &self.0[..SHORT_LENGTH]
    }
}

impl TryFrom<String> for Commit {
    type Error = UpdateError;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        Self::parse(&text)
    }
}

impl From<Commit> for String {
    fn from(commit: Commit) -> Self {
        commit.0
    }
}

impl fmt::Display for Commit {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Release {
    pub commit: Commit,
    pub summary: String,
}

#[derive(Deserialize)]
struct Runs {
    workflow_runs: Vec<Run>,
}

#[derive(Deserialize)]
struct Run {
    head_sha: Commit,
    #[serde(default)]
    display_title: String,
}

fn newest(runs: Runs) -> Result<Release, UpdateError> {
    runs.workflow_runs
        .into_iter()
        .next()
        .map(|run| Release {
            commit: run.head_sha,
            summary: run.display_title,
        })
        .ok_or(UpdateError::NothingPublished)
}

fn refusal(answer: &Incoming, now: u64) -> UpdateError {
    match (answer.number(LOOKUPS_LEFT), answer.number(LOOKUPS_RESET_AT)) {
        (Some(0), Some(reset)) => UpdateError::RateLimited {
            minutes: (reset.saturating_sub(now) / 60 + 1).min(LONGEST_LIMIT_MINUTES),
        },
        _ => UpdateError::LookupRefused {
            status: answer.status,
        },
    }
}

pub(crate) async fn latest(https: &HttpsClient) -> Result<Release, UpdateError> {
    let passed_on_main = format!(
        "https://api.github.com/repos/{REPOSITORY}/actions/workflows/ci.yml/runs?branch=main&event=push&status=success&per_page=1"
    );
    let request = Outgoing::new(Method::GET, passed_on_main)
        .header(header::ACCEPT, "application/vnd.github+json");

    let answer = https.send(request).await.map_err(UpdateError::Lookup)?;

    if !answer.is_success() {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_secs());

        return Err(refusal(&answer, now));
    }

    newest(answer.json().ok_or(UpdateError::LookupUnreadable)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    const HASH: &str = "00ce82b736004d8803ce5242e102b133b9ff665c";

    #[test]
    fn only_a_full_hash_is_a_commit() {
        assert_eq!(Commit::parse(HASH).unwrap().short(), "00ce82b");
        assert!(Commit::parse("00ce82b").is_err());
        assert!(Commit::parse(&"../".repeat(14)[..40]).is_err());
    }

    #[test]
    fn a_stamped_version_names_its_commit() {
        let stamped = Commit::in_version(&format!("vibecord 0.1.0+{HASH}\n"));

        assert_eq!(stamped, Some(Commit::parse(HASH).unwrap()));
        assert_eq!(Commit::in_version("vibecord 0.1.0"), None);
    }

    #[test]
    fn a_used_up_allowance_says_when_it_comes_back() {
        let refused = |headers: &[(&'static str, &'static str)]| Incoming {
            status: 403,
            headers: headers
                .iter()
                .map(|(name, value)| {
                    (
                        header::HeaderName::from_static(name),
                        header::HeaderValue::from_static(value),
                    )
                })
                .collect(),
            body: Vec::new(),
        };

        let limited = refused(&[(LOOKUPS_LEFT, "0"), (LOOKUPS_RESET_AT, "1000")]);

        assert!(matches!(
            refusal(&limited, 400),
            UpdateError::RateLimited { minutes: 11 }
        ));
        assert!(matches!(
            refusal(&limited, 2000),
            UpdateError::RateLimited { minutes: 1 }
        ));
        assert!(matches!(
            refusal(&refused(&[(LOOKUPS_LEFT, "7")]), 400),
            UpdateError::LookupRefused { status: 403 }
        ));
    }

    #[test]
    fn the_newest_run_that_passed_is_the_release() {
        let runs = |json: &str| serde_json::from_str::<Runs>(json).unwrap();

        let release = newest(runs(&format!(
            r#"{{"workflow_runs":[{{"head_sha":"{HASH}","display_title":"Add CI","id":1}}]}}"#
        )))
        .unwrap();

        assert_eq!(release.commit.as_str(), HASH);
        assert_eq!(release.summary, "Add CI");
        assert!(matches!(
            newest(runs(r#"{"workflow_runs":[]}"#)),
            Err(UpdateError::NothingPublished)
        ));
    }
}
