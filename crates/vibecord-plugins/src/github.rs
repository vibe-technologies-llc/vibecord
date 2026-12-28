use serde_json::Value;

pub const API: &str = "https://api.github.com";
const MAX_LOGIN: usize = 39;

pub fn is_login(login: &str) -> bool {
    (1..=MAX_LOGIN).contains(&login.len())
        && login
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
}

pub fn linked_login(profile: &Value) -> Option<&str> {
    profile
        .get("connected_accounts")?
        .as_array()?
        .iter()
        .find(|account| account.get("type").and_then(Value::as_str) == Some("github"))?
        .get("name")?
        .as_str()
        .filter(|login| is_login(login))
}
