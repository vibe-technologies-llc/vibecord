use http::Method;
use serde_json::{Map, Value, json};
use vibecord_plugin_api::{Condition, Fetch, FetchResponse, PluginSettings, SettingSpec};

use super::languages;
use crate::encoding::percent_encode;

pub const SERVICE: &str = "service";
pub const SERVICE_URL: &str = "service_url";
pub const DEEPL_KEY: &str = "deepl_key";
pub const TARGET: &str = "target_language";
pub const AUTO: &str = "auto";

const GOOGLE: &str = "google";
const DEEPL: &str = "deepl";
const DEFAULT_SERVICE: &str = "https://translate.googleapis.com/translate_a/single";
const DEEPL_PRO: &str = "https://api.deepl.com/v2/translate";
const DEEPL_FREE: &str = "https://api-free.deepl.com/v2/translate";
const DEEPL_FREE_SUFFIX: &str = ":fx";
pub const FORM_TYPE: &str = "application/x-www-form-urlencoded";
const TOO_MANY_REQUESTS: u16 = 429;

pub const SERVICE_SETTING: SettingSpec = SettingSpec::choice(
    SERVICE,
    "Which service translates.",
    GOOGLE,
    &[(GOOGLE, "Google Translate"), (DEEPL, "DeepL")],
);
pub const URL_SETTING: SettingSpec = SettingSpec::text(
    SERVICE_URL,
    "The Google Translate endpoint the text is sent to.",
    DEFAULT_SERVICE,
)
.requires(&[Condition::Is(SERVICE, GOOGLE)]);
pub const KEY_SETTING: SettingSpec = SettingSpec::text(
    DEEPL_KEY,
    "Your DeepL API key; a key ending in :fx goes to the free API.",
    "",
)
.secret()
.requires(&[Condition::Is(SERVICE, DEEPL)]);
pub const TARGET_SETTING: SettingSpec = SettingSpec::text(
    TARGET,
    "Language code to translate into, such as en, de or pt-BR.",
    "en",
);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Translation {
    pub text: String,
    pub source: Option<String>,
}

impl Translation {
    pub fn is_already_in(&self, language: &str) -> bool {
        self.source
            .as_deref()
            .is_some_and(|source| languages::base(source) == languages::base(language))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Translator {
    Google { url: String },
    DeepL { key: String },
}

impl Default for Translator {
    fn default() -> Self {
        Self::Google {
            url: DEFAULT_SERVICE.to_owned(),
        }
    }
}

pub fn is_language_code(code: &str) -> bool {
    (2..=12).contains(&code.len())
        && code
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

fn deepl_target(code: &str) -> String {
    match code.to_ascii_lowercase().as_str() {
        "en" => "EN-US".to_owned(),
        "pt" => "PT-BR".to_owned(),
        "zh" | "zh-cn" => "ZH-HANS".to_owned(),
        "zh-tw" => "ZH-HANT".to_owned(),
        _ => code.to_ascii_uppercase(),
    }
}

fn parse_google(answer: &Value) -> Option<(String, Option<&str>)> {
    let text = answer
        .get(0)?
        .as_array()?
        .iter()
        .filter_map(|segment| segment.get(0).and_then(Value::as_str))
        .collect();

    Some((text, answer.get(2).and_then(Value::as_str)))
}

fn parse_deepl(answer: &Value) -> Option<(String, Option<&str>)> {
    let first = answer.get("translations")?.get(0)?;
    let text = first.get("text")?.as_str()?.to_owned();

    Some((
        text,
        first
            .get("detected_source_language")
            .and_then(Value::as_str),
    ))
}

impl Translator {
    pub fn configured(settings: &PluginSettings) -> Self {
        if settings.text(SERVICE) == DEEPL {
            Self::DeepL {
                key: settings.text(DEEPL_KEY).trim().to_owned(),
            }
        } else {
            Self::Google {
                url: settings.address(SERVICE_URL).to_owned(),
            }
        }
    }

    pub fn name(&self) -> &'static str {
        match self {
            Self::Google { .. } => "Google Translate",
            Self::DeepL { .. } => "DeepL",
        }
    }

    pub fn is_ready(&self) -> bool {
        !matches!(self, Self::DeepL { key } if key.is_empty())
    }

    pub fn request(&self, source: &str, target: &str, text: &str) -> Fetch {
        match self {
            Self::Google { url } => {
                let separator = if url.contains('?') { '&' } else { '?' };
                let url = format!(
                    "{url}{separator}client=gtx&sl={}&tl={}&dt=t",
                    percent_encode(source),
                    percent_encode(target)
                );
                let form = format!("q={}", percent_encode(text));

                Fetch::web(Method::POST, url).bytes(FORM_TYPE, form.into_bytes())
            }

            Self::DeepL { key } => {
                let host = if key.ends_with(DEEPL_FREE_SUFFIX) {
                    DEEPL_FREE
                } else {
                    DEEPL_PRO
                };
                let mut body = Map::from_iter([
                    ("text".to_owned(), json!([text])),
                    ("target_lang".to_owned(), json!(deepl_target(target))),
                ]);

                if source != AUTO {
                    let base = languages::base(source).to_ascii_uppercase();

                    body.insert("source_lang".to_owned(), json!(base));
                }

                Fetch::web(Method::POST, host)
                    .header("authorization", format!("DeepL-Auth-Key {key}"))
                    .json(Value::Object(body))
                    .without_redirects()
            }
        }
    }

    pub fn parse(&self, answer: &Value) -> Option<Translation> {
        let (text, source) = match self {
            Self::Google { .. } => parse_google(answer)?,
            Self::DeepL { .. } => parse_deepl(answer)?,
        };

        if text.trim().is_empty() {
            return None;
        }

        Some(Translation {
            text: text.trim_end().to_owned(),
            source: source.map(str::to_ascii_lowercase),
        })
    }

    pub fn refusal(&self, response: &FetchResponse) -> String {
        if response.status == TOO_MANY_REQUESTS {
            format!(
                "{} is turning requests from this machine away for now; try again in a few minutes.",
                self.name()
            )
        } else {
            format!(
                "{} refused the request (HTTP {}).",
                self.name(),
                response.status
            )
        }
    }
}
