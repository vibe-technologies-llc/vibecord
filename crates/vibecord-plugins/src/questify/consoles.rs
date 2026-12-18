use std::collections::BTreeSet;

use serde_json::Value;

use super::model::{Console, task_type};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct LinkedConsoles {
    known: Option<BTreeSet<Console>>,
    asked: bool,
}

impl LinkedConsoles {
    pub(super) fn from_ready(ready: &Value) -> Self {
        let mut linked = Self::default();

        if let Some(accounts) = ready.get("connected_accounts") {
            linked.learn(accounts);
        }

        linked
    }

    pub(super) fn learn(&mut self, accounts: &Value) {
        let Some(accounts) = accounts.as_array() else {
            return;
        };

        self.known = Some(
            accounts
                .iter()
                .filter(|account| account.get("revoked").and_then(Value::as_bool) != Some(true))
                .filter_map(|account| account.get("type").and_then(Value::as_str))
                .filter_map(Console::from_connection)
                .collect(),
        );
        self.asked = false;
    }

    pub(super) fn start_asking(&mut self) -> bool {
        self.known.is_none() && !std::mem::replace(&mut self.asked, true)
    }

    pub(super) fn asking_failed(&mut self) {
        self.asked = false;
    }

    pub(super) fn can_run(&self, task: &str) -> bool {
        self.linked_for(task).unwrap_or(false)
    }

    pub(super) fn may_run(&self, task: &str) -> bool {
        self.linked_for(task).unwrap_or(true)
    }

    fn linked_for(&self, task: &str) -> Option<bool> {
        let Some(console) = task_type(task).and_then(|task| task.console) else {
            return Some(true);
        };

        self.known.as_ref().map(|known| known.contains(&console))
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    const PLAYSTATION: &str = "PLAY_ON_PLAYSTATION";
    const XBOX: &str = "PLAY_ON_XBOX";

    #[test]
    fn a_console_task_runs_only_with_that_console_linked() {
        let linked = LinkedConsoles::from_ready(&json!({
            "connected_accounts": [{ "type": "steam" }, { "type": "xbox", "revoked": false }]
        }));

        assert!(linked.can_run(XBOX));
        assert!(!linked.can_run(PLAYSTATION));
        assert!(!linked.may_run(PLAYSTATION));
        assert!(linked.can_run("PLAY_ON_DESKTOP"));
    }

    #[test]
    fn a_revoked_console_account_is_not_linked() {
        let linked = LinkedConsoles::from_ready(&json!({
            "connected_accounts": [{ "type": "playstation", "revoked": true }]
        }));

        assert!(!linked.can_run(PLAYSTATION));
    }

    #[test]
    fn unknown_accounts_start_nothing_and_are_asked_for_once() {
        let mut unknown = LinkedConsoles::from_ready(&json!({}));

        assert!(!unknown.can_run(XBOX));
        assert!(unknown.may_run(XBOX));
        assert!(unknown.can_run("WATCH_VIDEO"));
        assert!(unknown.start_asking());
        assert!(!unknown.start_asking());

        unknown.asking_failed();

        assert!(unknown.start_asking());

        unknown.learn(&json!([]));

        assert!(!unknown.start_asking());
        assert!(!unknown.may_run(XBOX));
    }
}
