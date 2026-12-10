use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Clone, Copy, Debug, Default, Hash, PartialEq, Eq, PartialOrd, Ord)]
pub struct Timestamp {
    pub unix_millis: i64,
}

impl Timestamp {
    pub const fn from_unix_millis(unix_millis: i64) -> Self {
        Self { unix_millis }
    }

    pub fn now() -> Self {
        let since_epoch = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();

        Self::from_unix_millis(i64::try_from(since_epoch.as_millis()).unwrap_or(i64::MAX))
    }

    pub const fn unix_seconds(self) -> i64 {
        self.unix_millis.div_euclid(1000)
    }

    pub fn markdown(self, style: TimestampStyle) -> String {
        format!("<t:{}:{}>", self.unix_seconds(), style.code())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TimestampStyle {
    ShortTime,
    ShortDateTime,
    Relative,
}

impl TimestampStyle {
    const fn code(self) -> char {
        match self {
            Self::ShortTime => 't',
            Self::ShortDateTime => 'f',
            Self::Relative => 'R',
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn markdown_uses_whole_seconds() {
        let moment = Timestamp::from_unix_millis(1_765_400_000_999);

        assert_eq!(
            moment.markdown(TimestampStyle::Relative),
            "<t:1765400000:R>"
        );
        assert_eq!(
            moment.markdown(TimestampStyle::ShortTime),
            "<t:1765400000:t>"
        );
    }
}
