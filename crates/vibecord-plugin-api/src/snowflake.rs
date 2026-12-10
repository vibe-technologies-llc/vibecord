use std::{fmt, str::FromStr};

use serde_json::Value;

use crate::Timestamp;

const DISCORD_EPOCH_MILLIS: i64 = 1_420_070_400_000;
const TIMESTAMP_SHIFT: u32 = 22;
const LOW_BITS_MASK: u64 = (1 << TIMESTAMP_SHIFT) - 1;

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

    pub fn minted(moment: Timestamp, sequence: u64) -> Self {
        let since_epoch = u64::try_from(moment.unix_millis - DISCORD_EPOCH_MILLIS).unwrap_or(0);

        Self((since_epoch << TIMESTAMP_SHIFT) | (sequence & LOW_BITS_MASK))
    }

    pub fn created_at(self) -> Timestamp {
        let since_epoch = i64::try_from(self.0 >> TIMESTAMP_SHIFT).unwrap_or(i64::MAX);

        Timestamp::from_unix_millis(since_epoch.saturating_add(DISCORD_EPOCH_MILLIS))
    }

    pub fn json(self) -> Value {
        Value::String(self.to_string())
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

    #[test]
    fn minted_ids_carry_their_creation_time() {
        let moment = Timestamp::from_unix_millis(1_765_400_000_123);

        let id = Snowflake::minted(moment, 7);

        assert_eq!(id.created_at(), moment);
        assert_eq!(id.0 & LOW_BITS_MASK, 7);
        assert_eq!(
            Snowflake(175928847299117063).created_at(),
            Timestamp::from_unix_millis(1_462_015_105_796)
        );
    }
}
