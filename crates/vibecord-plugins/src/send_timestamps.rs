use jiff::{civil::Time, tz::TimeZone};
use serde_json::Value;
use vibecord_plugin_api::{
    HookContext, Plugin, PluginMeta, RequestFlow, RequestHead, RestRequest, Timestamp,
    TimestampStyle,
};

use crate::routes;

const NOON: i8 = 12;
const ESCAPE: char = '\\';

static META: PluginMeta = PluginMeta {
    id: "send-timestamps",
    name: "Send Timestamps",
    description: "Turns a time in angle brackets, such as <14:30> or <2:30pm>, into a Discord timestamp for today, so everyone reads it in their own time zone.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[],
    chat_commands: &[],
    settings: &[],
};

pub struct SendTimestamps {
    zone: TimeZone,
}

impl SendTimestamps {
    pub fn new() -> Self {
        Self::in_zone(TimeZone::system())
    }

    fn in_zone(zone: TimeZone) -> Self {
        Self { zone }
    }

    fn today_at(&self, now: Timestamp, time: Time) -> Option<Timestamp> {
        let today = jiff::Timestamp::from_millisecond(now.unix_millis)
            .ok()?
            .to_zoned_datetime(self.zone.clone())
            .date();
        let moment = self.zone.to_zoned_datetime(today.to_datetime(time)).ok()?;

        Some(Timestamp::from_unix_millis(
            moment.timestamp().as_millisecond(),
        ))
    }

    fn replaced(&self, text: &str, now: Timestamp) -> Option<String> {
        let mut output = String::with_capacity(text.len());
        let mut rest = text;
        let mut changed = false;

        while let Some(open) = rest.find('<') {
            let escaped = rest[..open].ends_with(ESCAPE);
            let after = &rest[open + 1..];
            let close = after.find('>');

            let stamp = close
                .filter(|_| !escaped)
                .and_then(|close| parse_time(&after[..close]))
                .and_then(|time| self.today_at(now, time));

            match (stamp, close) {
                (Some(stamp), Some(close)) => {
                    output.push_str(&rest[..open]);
                    output.push_str(&stamp.markdown(TimestampStyle::ShortTime));
                    rest = &after[close + 1..];
                    changed = true;
                }

                _ => {
                    output.push_str(&rest[..=open]);
                    rest = after;
                }
            }
        }

        output.push_str(rest);

        changed.then_some(output)
    }
}

impl Default for SendTimestamps {
    fn default() -> Self {
        Self::new()
    }
}

fn parse_time(text: &str) -> Option<Time> {
    let lowered = text.trim().to_ascii_lowercase();
    let (clock, meridiem) = match lowered
        .strip_suffix("am")
        .or_else(|| lowered.strip_suffix("a.m."))
    {
        Some(clock) => (clock.trim_end(), Some(false)),
        None => match lowered
            .strip_suffix("pm")
            .or_else(|| lowered.strip_suffix("p.m."))
        {
            Some(clock) => (clock.trim_end(), Some(true)),
            None => (lowered.as_str(), None),
        },
    };

    let mut parts = clock.split(':');

    let hour_text = parts.next()?;
    let minute_text = parts.next()?;
    let second_text = parts.next();

    if parts.next().is_some()
        || !(1..=2).contains(&hour_text.len())
        || minute_text.len() != 2
        || second_text.is_some_and(|seconds| seconds.len() != 2)
    {
        return None;
    }

    let number = |digits: &str| -> Option<i8> {
        digits
            .bytes()
            .all(|byte| byte.is_ascii_digit())
            .then(|| digits.parse().ok())
            .flatten()
    };

    let mut hour = number(hour_text)?;
    let minute = number(minute_text)?;
    let second = second_text.map_or(Some(0), number)?;

    match meridiem {
        Some(_) if !(1..=NOON).contains(&hour) => return None,
        Some(false) if hour == NOON => hour = 0,
        Some(true) if hour != NOON => hour += NOON,
        _ => {}
    }

    Time::new(hour, minute, second, 0).ok()
}

impl Plugin for SendTimestamps {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn wants_request(&self, head: &RequestHead) -> bool {
        routes::is_message_send(head) || routes::is_message_edit(head)
    }

    fn on_request(&mut self, context: HookContext<'_>, request: &mut RestRequest) -> RequestFlow {
        let content = request
            .body
            .as_mut()
            .and_then(|body| body.get_mut("content"));

        if let Some(Value::String(text)) = content
            && let Some(replaced) = self.replaced(text, context.now)
        {
            *text = replaced;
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
    use crate::testing::{NOW, context, request};

    fn berlin() -> SendTimestamps {
        let zone =
            TimeZone::get("Europe/Berlin").unwrap_or_else(|_| TimeZone::fixed(jiff::tz::offset(1)));

        SendTimestamps::in_zone(zone)
    }

    #[test]
    fn times_are_read_in_24_and_12_hour_form() {
        let time = |hour, minute, second| Time::new(hour, minute, second, 0).ok();

        assert_eq!(parse_time("14:30"), time(14, 30, 0));
        assert_eq!(parse_time("9:05:07"), time(9, 5, 7));
        assert_eq!(parse_time("2:30pm"), time(14, 30, 0));
        assert_eq!(parse_time("12:00 AM"), time(0, 0, 0));
        assert_eq!(parse_time("12:15pm"), time(12, 15, 0));
        assert_eq!(parse_time("13:00pm"), None);
        assert_eq!(parse_time("24:00"), None);
        assert_eq!(parse_time("1:5"), None);
        assert_eq!(parse_time("@123"), None);
        assert_eq!(parse_time("t:1765400000:R"), None);
    }

    #[test]
    fn a_time_becomes_todays_timestamp_in_the_local_zone() {
        assert_eq!(
            berlin()
                .replaced("meet at <22:00>, not <@123> or \\<9:00>", NOW)
                .as_deref(),
            Some("meet at <t:1765400400:t>, not <@123> or \\<9:00>")
        );
        assert_eq!(berlin().replaced("no times <here>", NOW), None);
    }

    #[test]
    fn outgoing_messages_get_timestamps() {
        let session = Session::default();
        let mut plugin = berlin();
        let mut send = request(
            Method::POST,
            "/api/v9/channels/1/messages",
            json!({ "content": "<10:00am>" }),
        );

        assert!(plugin.wants_request(&send.head));

        plugin.on_request(context(&session), &mut send);

        assert_eq!(send.body.unwrap()["content"], json!("<t:1765357200:t>"));
    }
}
