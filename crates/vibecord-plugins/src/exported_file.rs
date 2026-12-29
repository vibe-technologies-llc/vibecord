use http::Method;
use vibecord_plugin_api::{Fetch, FetchError, FetchTarget, Fetched, Timestamp};

pub const JSON_CONTENT_TYPE: &str = "application/json";
pub const TEXT_CONTENT_TYPE: &str = "text/plain; charset=utf-8";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    Saved { file: String },
    NoFileStore,
    Failed { file: String },
}

pub fn file_name(prefix: &str, now: Timestamp, extension: &str) -> String {
    format!("{prefix}-{}.{extension}", now.unix_millis)
}

pub fn write(
    file: impl Into<String>,
    content_type: &str,
    data: Vec<u8>,
    tag: impl Into<String>,
) -> Fetch {
    Fetch::stored(Method::PUT, file)
        .bytes(content_type, data)
        .tagged(tag)
}

pub fn write_json(file: impl Into<String>, data: Vec<u8>, tag: impl Into<String>) -> Fetch {
    write(file, JSON_CONTENT_TYPE, data, tag)
}

pub fn write_text(file: impl Into<String>, data: Vec<u8>, tag: impl Into<String>) -> Fetch {
    write(file, TEXT_CONTENT_TYPE, data, tag)
}

pub fn stored_key(fetch: &Fetch) -> String {
    match &fetch.target {
        FetchTarget::Stored { key } => key.clone(),
        _ => String::new(),
    }
}

pub fn outcome(fetched: &Fetched) -> Outcome {
    let file = stored_key(&fetched.fetch);

    match &fetched.result {
        Ok(response) if response.is_success() => Outcome::Saved { file },
        Err(FetchError::NoFileStore) => Outcome::NoFileStore,
        Ok(_) | Err(_) => Outcome::Failed { file },
    }
}

impl Outcome {
    pub fn answer(
        &self,
        plugin_id: &str,
        what: &str,
        saved: impl FnOnce(&str) -> String,
    ) -> String {
        match self {
            Self::Saved { file } => saved(&format!("plugins/{plugin_id}/{file}")),

            Self::NoFileStore => {
                format!("Could not export {what}: no directory for plugins' files is configured.")
            }

            Self::Failed { file } => {
                format!("Could not write `plugins/{plugin_id}/{file}` in vibecord's data folder.")
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use vibecord_plugin_api::{FetchError, FetchResponse};

    use super::*;
    use crate::testing::{NOW, fetched};

    #[test]
    fn names_and_fetches_use_stored_put() {
        let name = file_name("friends", NOW, "json");
        let fetch = write_json(name.clone(), b"{}".to_vec(), "export");

        assert_eq!(name, format!("friends-{}.json", NOW.unix_millis));
        assert_eq!(fetch.method, Method::PUT);
        assert_eq!(fetch.target, FetchTarget::Stored { key: name });
        assert_eq!(fetch.tag, "export");
    }

    #[test]
    fn outcome_distinguishes_saved_missing_store_and_failure() {
        let fetch = write_json("friends-1.json", b"{}".to_vec(), "export");

        let saved = outcome(&fetched(fetch.clone(), 204));
        let missing_store = outcome(&Fetched {
            fetch: fetch.clone(),
            result: Err(FetchError::NoFileStore),
        });
        let failed = outcome(&Fetched {
            fetch,
            result: Ok(FetchResponse {
                status: 500,
                content_type: None,
                body: Vec::new(),
            }),
        });

        assert_eq!(
            saved.answer("export-messages", "your friends list", |path| {
                format!("Saved `{path}`.")
            }),
            "Saved `plugins/export-messages/friends-1.json`."
        );
        assert_eq!(
            missing_store.answer("export-messages", "your friends list", |_| String::new()),
            "Could not export your friends list: no directory for plugins' files is configured."
        );
        assert_eq!(
            failed.answer("export-messages", "your friends list", |_| String::new()),
            "Could not write `plugins/export-messages/friends-1.json` in vibecord's data folder."
        );
    }
}
