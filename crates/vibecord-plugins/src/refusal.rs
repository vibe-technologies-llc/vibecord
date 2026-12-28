use serde_json::Value;
use vibecord_plugin_api::Fetched;

pub fn of(fetched: &Fetched) -> Option<String> {
    match &fetched.result {
        Ok(response) if response.is_success() => None,
        Ok(response) => Some(
            response
                .json()
                .and_then(|body| {
                    body.get("message")
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                })
                .unwrap_or_else(|| format!("HTTP {}", response.status)),
        ),
        Err(error) => Some(error.to_string()),
    }
}
