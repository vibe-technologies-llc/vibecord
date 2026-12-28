use std::time::Duration;

use serde_json::Value;
use vibecord_plugin_api::{Fetched, RestRequest};

use super::service::{AUTO, Translator, is_language_code};
use crate::prose::{self, Segment};

const OUTGOING_TAG: &str = "outgoing";
const OUTGOING_LIMIT: Duration = Duration::from_secs(4);
const MESSAGE_LIMIT: usize = 2000;
const PLACEHOLDER_OPENING: &str = "[[";

#[derive(Default)]
pub struct Outgoing {
    pub enabled: bool,
    pub source: String,
    pub target: String,
}

struct Protected {
    text: String,
    kept: Vec<String>,
}

fn placeholder(index: usize) -> String {
    format!("[[{index}]]")
}

fn protect(content: &str) -> Option<Protected> {
    if prose::is_command_like(content) || content.contains(PLACEHOLDER_OPENING) {
        return None;
    }

    let mut text = String::new();
    let mut kept = Vec::new();
    let mut has_words = false;

    for segment in prose::segments(content) {
        match segment {
            Segment::Prose(prose) => {
                has_words |= prose.chars().any(char::is_alphabetic);
                text.push_str(prose);
            }

            Segment::Verbatim(verbatim) => {
                text.push_str(&placeholder(kept.len()));
                kept.push(verbatim.to_owned());
            }
        }
    }

    has_words.then_some(Protected { text, kept })
}

impl Protected {
    fn restore(&self, translated: &str) -> Option<String> {
        let mut restored = translated.to_owned();

        for (index, verbatim) in self.kept.iter().enumerate() {
            let placeholder = placeholder(index);

            if restored.matches(&placeholder).count() != 1 {
                return None;
            }

            restored = restored.replacen(&placeholder, verbatim, 1);
        }

        Some(restored)
    }
}

fn content(request: &RestRequest) -> Option<&str> {
    request.body.as_ref()?.get("content")?.as_str()
}

impl Outgoing {
    pub fn fetch(
        &self,
        translator: &Translator,
        request: &RestRequest,
    ) -> Option<vibecord_plugin_api::Fetch> {
        let source_is_valid = self.source == AUTO || is_language_code(&self.source);

        if !self.enabled
            || !translator.is_ready()
            || !source_is_valid
            || !is_language_code(&self.target)
        {
            return None;
        }

        let protected = protect(content(request)?)?;

        Some(
            translator
                .request(&self.source, &self.target, &protected.text)
                .tagged(OUTGOING_TAG)
                .within(OUTGOING_LIMIT),
        )
    }

    pub fn apply(&self, translator: &Translator, request: &mut RestRequest, fetched: &[Fetched]) {
        let Some(original) = content(request).map(str::to_owned) else {
            return;
        };
        let Some(protected) = protect(&original) else {
            return;
        };

        let translated = Fetched::tagged(fetched, OUTGOING_TAG)
            .and_then(Fetched::success_json)
            .and_then(|answer| translator.parse(&answer))
            .filter(|translation| !translation.is_already_in(&self.target))
            .and_then(|translation| protected.restore(&translation.text))
            .filter(|text| text.chars().count() <= MESSAGE_LIMIT.max(original.chars().count()));

        if let Some(translated) = translated
            && let Some(body) = request.body.as_mut()
        {
            body["content"] = Value::String(translated);
        }
    }
}
