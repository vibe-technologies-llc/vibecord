use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;

pub type Snapshot = BTreeMap<String, BTreeMap<String, Value>>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Change {
    pub plugin: String,
    pub key: String,
    pub value: Option<Value>,
}

fn get<'a>(snapshot: &'a Snapshot, plugin: &str, key: &str) -> Option<&'a Value> {
    snapshot.get(plugin)?.get(key)
}

fn keys<'a>(snapshots: &[&'a Snapshot]) -> BTreeSet<(&'a str, &'a str)> {
    snapshots
        .iter()
        .flat_map(|snapshot| {
            snapshot.iter().flat_map(|(plugin, settings)| {
                settings
                    .keys()
                    .map(move |key| (plugin.as_str(), key.as_str()))
            })
        })
        .collect()
}

pub fn merge(base: &Snapshot, local: &Snapshot, remote: &Snapshot) -> Snapshot {
    let mut merged = Snapshot::new();

    for (plugin, key) in keys(&[base, local, remote]) {
        let ours = get(local, plugin, key);
        let theirs = get(remote, plugin, key);
        let before = get(base, plugin, key);

        let kept = if ours == theirs || ours == before {
            theirs
        } else {
            ours
        };

        if let Some(value) = kept {
            merged
                .entry(plugin.to_owned())
                .or_default()
                .insert(key.to_owned(), value.clone());
        }
    }

    merged
}

pub fn changes(from: &Snapshot, to: &Snapshot) -> Vec<Change> {
    keys(&[from, to])
        .into_iter()
        .filter_map(|(plugin, key)| {
            let after = get(to, plugin, key);

            (get(from, plugin, key) != after).then(|| Change {
                plugin: plugin.to_owned(),
                key: key.to_owned(),
                value: after.cloned(),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn snapshot(value: Value) -> Snapshot {
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn each_side_keeps_what_only_it_changed_and_ours_wins_a_clash() {
        let base = snapshot(json!({
            "a": { "enabled": false, "x": 1, "gone": true, "dropped_there": 5 },
        }));
        let local = snapshot(json!({
            "a": { "enabled": true, "x": 2, "dropped_there": 5 },
            "b": { "enabled": true },
        }));
        let remote = snapshot(json!({
            "a": { "enabled": false, "x": 3, "gone": true, "new": "n" },
        }));

        assert_eq!(
            merge(&base, &local, &remote),
            snapshot(json!({
                "a": { "enabled": true, "x": 2, "new": "n" },
                "b": { "enabled": true },
            }))
        );
    }

    #[test]
    fn the_first_sync_takes_the_union_with_ours_on_top() {
        let local = snapshot(json!({ "a": { "x": 1 } }));
        let remote = snapshot(json!({ "a": { "x": 2, "y": 3 } }));

        assert_eq!(
            merge(&Snapshot::new(), &local, &remote),
            snapshot(json!({ "a": { "x": 1, "y": 3 } }))
        );
    }

    #[test]
    fn changes_list_every_key_that_differs() {
        let from = snapshot(json!({ "a": { "x": 1, "y": 2 } }));
        let to = snapshot(json!({ "a": { "x": 1, "z": 3 }, "b": { "enabled": true } }));

        assert_eq!(
            changes(&from, &to),
            vec![
                Change {
                    plugin: "a".into(),
                    key: "y".into(),
                    value: None
                },
                Change {
                    plugin: "a".into(),
                    key: "z".into(),
                    value: Some(json!(3))
                },
                Change {
                    plugin: "b".into(),
                    key: "enabled".into(),
                    value: Some(json!(true))
                },
            ]
        );
    }
}
