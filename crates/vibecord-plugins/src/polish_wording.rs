use std::borrow::Cow;

use serde_json::Value;
use vibecord_plugin_api::{
    HookContext, Plugin, PluginMeta, PluginSettings, RequestFlow, RequestHead, RestRequest,
    SettingSpec,
};

use crate::{
    prose::{self, Segment, Sentences},
    routes,
};

const APOSTROPHES: &str = "apostrophes";
const CAPITALS: &str = "capitals";
const FULL_STOP: &str = "full_stop";

const CONTRACTIONS: &[(&str, &str)] = &[
    ("aint", "ain't"),
    ("arent", "aren't"),
    ("cant", "can't"),
    ("couldnt", "couldn't"),
    ("couldve", "could've"),
    ("didnt", "didn't"),
    ("doesnt", "doesn't"),
    ("dont", "don't"),
    ("hadnt", "hadn't"),
    ("hasnt", "hasn't"),
    ("havent", "haven't"),
    ("heres", "here's"),
    ("hes", "he's"),
    ("hows", "how's"),
    ("im", "I'm"),
    ("isnt", "isn't"),
    ("itll", "it'll"),
    ("ive", "I've"),
    ("mustnt", "mustn't"),
    ("neednt", "needn't"),
    ("shes", "she's"),
    ("shouldnt", "shouldn't"),
    ("shouldve", "should've"),
    ("thats", "that's"),
    ("theres", "there's"),
    ("theyd", "they'd"),
    ("theyll", "they'll"),
    ("theyre", "they're"),
    ("theyve", "they've"),
    ("wasnt", "wasn't"),
    ("werent", "weren't"),
    ("weve", "we've"),
    ("whats", "what's"),
    ("wheres", "where's"),
    ("whos", "who's"),
    ("wont", "won't"),
    ("wouldnt", "wouldn't"),
    ("wouldve", "would've"),
    ("youd", "you'd"),
    ("youll", "you'll"),
    ("youre", "you're"),
    ("youve", "you've"),
];

const PRONOUN_FORMS: &[&str] = &["i", "i'm", "i've", "i'll", "i'd"];

static META: PluginMeta = PluginMeta {
    id: "polish-wording",
    name: "Polish Wording",
    description: "Tidies the messages you send: adds missing apostrophes, capitalises sentences and a lone i, and ends them with a full stop. Code and links stay as typed.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[],
    chat_commands: &[],
    settings: &[
        SettingSpec::bool(
            APOSTROPHES,
            "Add the apostrophe to words such as dont, cant and im.",
            true,
        ),
        SettingSpec::bool(
            CAPITALS,
            "Capitalise the start of each sentence and a lone i.",
            true,
        ),
        SettingSpec::bool(FULL_STOP, "End messages with a full stop.", true),
    ],
};

#[derive(Default)]
pub struct PolishWording {
    apostrophes: bool,
    capitals: bool,
    full_stop: bool,
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '\'' | '’' | '_')
}

fn stands_alone(before: &str, after: &str) -> bool {
    let joined_after = after
        .strip_prefix('.')
        .is_some_and(|rest| rest.starts_with(char::is_alphanumeric));

    !before.ends_with(['.', '-', '\\']) && !joined_after && !after.starts_with(['-', ')'])
}

fn matching_case(typed: &str, fixed: &str) -> Option<String> {
    let shouted = typed.len() > 1 && !typed.contains(char::is_lowercase);

    if shouted {
        return (typed != "IM").then(|| fixed.to_uppercase());
    }

    let mut letters = fixed.chars();

    let first = letters.next()?;

    Some(if typed.starts_with(char::is_uppercase) {
        first.to_uppercase().chain(letters).collect()
    } else {
        fixed.to_owned()
    })
}

impl PolishWording {
    fn word(&self, typed: &str) -> Option<String> {
        let lowered = typed.to_lowercase();

        if self.capitals
            && typed.starts_with('i')
            && PRONOUN_FORMS.contains(&lowered.replace('’', "'").as_str())
        {
            return Some(format!("I{}", &typed[1..]));
        }

        if !self.apostrophes {
            return None;
        }

        CONTRACTIONS
            .iter()
            .find(|(plain, _)| *plain == lowered)
            .and_then(|(_, fixed)| matching_case(typed, fixed))
    }

    fn words(&self, text: &str) -> String {
        let mut output = String::with_capacity(text.len());
        let mut rest = text;

        while let Some(start) = rest.find(is_word) {
            output.push_str(&rest[..start]);

            let from = &rest[start..];
            let end = from.find(|c| !is_word(c)).unwrap_or(from.len());

            let (typed, after) = from.split_at(end);

            let fixed = stands_alone(&output, after)
                .then(|| self.word(typed))
                .flatten();

            output.push_str(fixed.as_deref().unwrap_or(typed));
            rest = after;
        }

        output.push_str(rest);
        output
    }

    fn polished(&self, content: &str) -> Option<String> {
        let mut sentences = Sentences::default();
        let ends_in_prose = matches!(prose::segments(content).last(), Some(Segment::Prose(_)));

        let rewritten = prose::rewrite(content, |segment| match segment {
            Segment::Prose(text) => {
                let fixed = self.words(text);

                if self.capitals {
                    Cow::Owned(sentences.capitalised(Segment::Prose(&fixed)).into_owned())
                } else {
                    Cow::Owned(fixed)
                }
            }

            Segment::Verbatim(text) => sentences.capitalised(Segment::Verbatim(text)),
        });

        if !self.full_stop || prose::is_command_like(content) || !ends_in_prose {
            return rewritten;
        }

        let current = rewritten.as_deref().unwrap_or(content);
        let ending = current.trim_end();

        if !ending.ends_with(char::is_alphanumeric) {
            return rewritten;
        }

        Some(format!("{ending}.{}", &current[ending.len()..]))
    }
}

impl Plugin for PolishWording {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn configure(&mut self, settings: &PluginSettings) {
        self.apostrophes = settings.bool(APOSTROPHES);
        self.capitals = settings.bool(CAPITALS);
        self.full_stop = settings.bool(FULL_STOP);
    }

    fn wants_request(&self, head: &RequestHead) -> bool {
        routes::is_message_send(head)
    }

    fn on_request(&mut self, _context: HookContext<'_>, request: &mut RestRequest) -> RequestFlow {
        let content = request
            .body
            .as_mut()
            .and_then(|body| body.get_mut("content"));

        if let Some(Value::String(text)) = content
            && let Some(polished) = self.polished(text)
        {
            *text = polished;
        }

        RequestFlow::Forward
    }
}

#[cfg(test)]
mod tests {
    use http::Method;
    use serde_json::json;
    use vibecord_plugin_api::Session;

    use super::*;
    use crate::testing::{configured, context, head, request};

    fn sent(overrides: Value, content: &str) -> String {
        let session = Session::default();
        let mut plugin = configured(PolishWording::default(), overrides);
        let mut send = request(
            Method::POST,
            "/api/v9/channels/1/messages",
            json!({ "content": content }),
        );

        assert!(plugin.wants_request(&send.head));

        plugin.on_request(context(&session), &mut send);

        send.body.unwrap()["content"].as_str().unwrap().to_owned()
    }

    #[test]
    fn apostrophes_capitals_and_the_full_stop_are_added() {
        assert_eq!(sent(json!({}), "dont do that"), "Don't do that.");
        assert_eq!(
            sent(json!({}), "im sure i can. DONT ask, i'm busy"),
            "I'm sure I can. DON'T ask, I'm busy."
        );
    }

    #[test]
    fn real_words_code_links_and_commands_stay() {
        for content in [
            "Well, we were ill. Shell and hell wed lets its id.",
            "`dont` https://dont.example/im",
            "<@1> :im: <t:5:R>",
            "!dont",
            "",
        ] {
            assert_eq!(sent(json!({}), content), content);
        }

        assert_eq!(sent(json!({}), "Run `im` now"), "Run `im` now.");
        assert_eq!(
            sent(json!({}), "See i.e. the cant.md file!"),
            "See i.e. the cant.md file!"
        );
        assert_eq!(
            sent(json!({}), "Look at https://a.example"),
            "Look at https://a.example"
        );
    }

    #[test]
    fn each_fix_is_its_own_setting() {
        let text = "i dont know";

        assert_eq!(sent(json!({ "apostrophes": false }), text), "I dont know.");
        assert_eq!(sent(json!({ "capitals": false }), text), "i don't know.");
        assert_eq!(sent(json!({ "full_stop": false }), text), "I don't know");
    }

    #[test]
    fn edits_and_odd_bodies_are_not_touched() {
        let session = Session::default();
        let mut plugin = configured(PolishWording::default(), json!({}));
        let mut send = request(
            Method::POST,
            "/api/v9/channels/1/messages",
            json!({ "content": 5 }),
        );

        plugin.on_request(context(&session), &mut send);

        assert_eq!(send.body.unwrap()["content"], json!(5));
        assert!(!plugin.wants_request(&head(Method::PATCH, "/api/v9/channels/1/messages/2")));
    }
}
