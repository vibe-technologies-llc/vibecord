use http::Method;
use serde_json::Value;
use vibecord_plugin_api::{Fetch, Fetched, Snowflake};

const INDEXING: u16 = 202;

pub const STILL_INDEXING: &str = "Discord is still indexing; try again.";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Order {
    Oldest,
    Newest,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Searched {
    Indexing,
    Refused,
    Found(Option<Value>),
}

pub fn request(
    guild: Option<Snowflake>,
    channel: Option<Snowflake>,
    in_dm: Snowflake,
    author: Snowflake,
    order: Order,
) -> Fetch {
    let order = match order {
        Order::Oldest => "asc",
        Order::Newest => "desc",
    };
    let query =
        format!("author_id={author}&sort_by=timestamp&sort_order={order}&include_nsfw=true");

    let route = match guild {
        Some(guild) => {
            let within = channel.map_or_else(String::new, |id| format!("&channel_id={id}"));

            format!("/guilds/{guild}/messages/search?{query}{within}")
        }

        None => format!("/channels/{in_dm}/messages/search?{query}"),
    };

    Fetch::discord(Method::GET, route)
}

fn hit(group: &Value, author: Snowflake) -> Option<&Value> {
    let messages = group.as_array()?;

    messages
        .iter()
        .find(|message| message.get("hit").and_then(Value::as_bool) == Some(true))
        .or_else(|| {
            messages.iter().find(|message| {
                message
                    .get("author")
                    .and_then(|sender| Snowflake::field(sender, "id"))
                    == Some(author)
            })
        })
}

pub fn read(fetched: &Fetched, author: Snowflake) -> Searched {
    let Some(response) = fetched.response() else {
        return Searched::Refused;
    };

    if response.status == INDEXING {
        return Searched::Indexing;
    }

    if !response.is_success() {
        return Searched::Refused;
    }

    let Some(body) = response.json() else {
        return Searched::Refused;
    };

    match body.get("messages").and_then(Value::as_array) {
        Some(groups) => {
            Searched::Found(groups.iter().find_map(|group| hit(group, author)).cloned())
        }

        None => Searched::Refused,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use vibecord_plugin_api::{FetchResponse, FetchTarget};

    use super::*;

    fn answered(status: u16, body: Value) -> Fetched {
        Fetched {
            fetch: Fetch::discord(Method::GET, "/x"),
            result: Ok(FetchResponse {
                status,
                content_type: None,
                body: body.to_string().into_bytes(),
            }),
        }
    }

    #[test]
    fn servers_search_the_guild_and_direct_messages_the_channel() {
        let server = request(
            Some(Snowflake(1)),
            Some(Snowflake(2)),
            Snowflake(2),
            Snowflake(7),
            Order::Oldest,
        );
        let direct = request(None, None, Snowflake(2), Snowflake(7), Order::Newest);

        assert_eq!(
            server.target,
            FetchTarget::Discord {
                route: "/guilds/1/messages/search?author_id=7&sort_by=timestamp&sort_order=asc&include_nsfw=true&channel_id=2".into()
            }
        );
        assert_eq!(
            direct.target,
            FetchTarget::Discord {
                route: "/channels/2/messages/search?author_id=7&sort_by=timestamp&sort_order=desc&include_nsfw=true".into()
            }
        );
    }

    #[test]
    fn the_authors_hit_is_picked_over_its_context() {
        let body = json!({ "messages": [[
            { "id": "1", "author": { "id": "8" } },
            { "id": "2", "author": { "id": "7" } },
        ]] });

        assert_eq!(
            read(&answered(200, body), Snowflake(7)),
            Searched::Found(Some(json!({ "id": "2", "author": { "id": "7" } })))
        );
        assert_eq!(
            read(&answered(200, json!({ "messages": [] })), Snowflake(7)),
            Searched::Found(None)
        );
        assert_eq!(
            read(&answered(202, json!({ "code": 110_000 })), Snowflake(7)),
            Searched::Indexing
        );
        assert_eq!(
            read(&answered(403, json!({})), Snowflake(7)),
            Searched::Refused
        );
        assert_eq!(
            read(&answered(200, json!([])), Snowflake(7)),
            Searched::Refused
        );
    }
}
