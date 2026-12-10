use std::{fmt, str::FromStr};

use serde_json::Value;

#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq, PartialOrd, Ord)]
pub struct Snowflake(pub u64);

impl Snowflake {
    pub fn from_json(value: &Value) -> Option<Self> {
        match value {
            Value::String(text) => text.parse().ok(),
            Value::Number(number) => number.as_u64().map(Self),
            _ => None,
        }
    }

    pub fn field(object: &Value, key: &str) -> Option<Self> {
        object.get(key).and_then(Self::from_json)
    }
}

impl FromStr for Snowflake {
    type Err = std::num::ParseIntError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        text.parse().map(Self)
    }
}

impl fmt::Display for Snowflake {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(formatter)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn reads_string_and_numeric_ids() {
        let object = json!({ "id": "1078264728100552744", "n": 42, "bad": "x" });

        assert_eq!(
            Snowflake::field(&object, "id"),
            Some(Snowflake(1078264728100552744))
        );
        assert_eq!(Snowflake::field(&object, "n"), Some(Snowflake(42)));
        assert_eq!(Snowflake::field(&object, "bad"), None);
        assert_eq!(Snowflake::field(&object, "missing"), None);
    }
}
