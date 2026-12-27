use crate::protocol::UpdateStage;

const COMMIT_CHARACTERS: usize = 7;
const SUMMARY_CHARACTERS: usize = 72;
const DETAIL_CHARACTERS: usize = 160;
const CHECK_NOW: &str = "Check now";
const UPDATE_NOW: &str = "Update now";

fn clipped(text: &str, limit: usize) -> String {
    let line = text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or_default();
    let mut characters = line.chars();

    let kept: String = characters.by_ref().take(limit).collect();

    if characters.next().is_some() {
        format!("{kept}…")
    } else {
        kept
    }
}

fn short(commit: &str) -> String {
    commit.chars().take(COMMIT_CHARACTERS).collect()
}

impl UpdateStage {
    pub fn description(&self) -> String {
        match self {
            Self::Unchecked => "No check for updates has been made yet.".to_owned(),

            Self::BuiltByHand => {
                "This copy was built by hand, so it isn't updated automatically.".to_owned()
            }

            Self::Checking => "Checking for updates…".to_owned(),
            Self::Current => "vibecord is up to date.".to_owned(),

            Self::Available { commit, summary } => {
                let summary = clipped(summary, SUMMARY_CHARACTERS);
                let commit = short(commit);

                if summary.is_empty() {
                    format!("A new version is available: {commit}.")
                } else {
                    format!("A new version is available: {commit}, “{summary}”.")
                }
            }

            Self::Building { commit } => format!("Building version {}…", short(commit)),

            Self::Ready { commit } => format!(
                "The new version, {}, is installed once Discord is closed.",
                short(commit)
            ),

            Self::Failed { detail } => {
                format!("Updating failed: {}", clipped(detail, DETAIL_CHARACTERS))
            }
        }
    }

    pub fn action(&self) -> Option<&'static str> {
        match self {
            Self::Unchecked | Self::Current | Self::Failed { .. } => Some(CHECK_NOW),
            Self::Available { .. } | Self::BuiltByHand => Some(UPDATE_NOW),
            Self::Checking | Self::Building { .. } | Self::Ready { .. } => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stage_offers_an_action_only_when_one_can_be_taken() {
        let commit = "0123456789abcdef".to_owned();

        assert_eq!(UpdateStage::Unchecked.action(), Some(CHECK_NOW));
        assert_eq!(UpdateStage::Current.action(), Some(CHECK_NOW));
        assert_eq!(
            UpdateStage::Failed {
                detail: String::new()
            }
            .action(),
            Some(CHECK_NOW)
        );
        assert_eq!(UpdateStage::BuiltByHand.action(), Some(UPDATE_NOW));
        assert_eq!(
            UpdateStage::Available {
                commit: commit.clone(),
                summary: String::new()
            }
            .action(),
            Some(UPDATE_NOW)
        );
        assert_eq!(UpdateStage::Checking.action(), None);
        assert_eq!(
            UpdateStage::Building {
                commit: commit.clone()
            }
            .action(),
            None
        );
        assert_eq!(UpdateStage::Ready { commit }.action(), None);
    }

    #[test]
    fn outside_text_is_cut_to_one_short_line_and_commits_to_seven_characters() {
        let available = UpdateStage::Available {
            commit: "0123456789abcdef".to_owned(),
            summary: format!("{}\nmore", "s".repeat(100)),
        };
        let failed = UpdateStage::Failed {
            detail: "\n  the build failed  \nerror: line two".to_owned(),
        };

        assert_eq!(
            available.description(),
            format!(
                "A new version is available: 0123456, “{}…”.",
                "s".repeat(SUMMARY_CHARACTERS)
            )
        );
        assert_eq!(failed.description(), "Updating failed: the build failed");
    }
}
