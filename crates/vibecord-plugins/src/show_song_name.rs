use serde_json::{Value, json};
use vibecord_plugin_api::{Dispatch, DispatchFlow, HookContext, Plugin, PluginMeta, Snowflake};

const EVENTS: &[&str] = &[
    "PRESENCE_UPDATE",
    "PRESENCES_REPLACE",
    "READY",
    "READY_SUPPLEMENTAL",
    "GUILD_CREATE",
    "GUILD_MEMBERS_CHUNK",
    "GUILD_MEMBER_LIST_UPDATE",
];
const LISTENING: u64 = 2;
const SPOTIFY: &str = "Spotify";
const SPOTIFY_PARTY: &str = "spotify:";
const DISPLAY_TYPE: &str = "status_display_type";
const SHOW_DETAILS: u64 = 2;

static META: PluginMeta = PluginMeta {
    id: "show-song-name",
    name: "Show Song Name",
    description: "Asks the client to show the song's name, not the artist, under people listening to Spotify.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[],
    chat_commands: &[],
    settings: &[],
};

pub struct ShowSongName;

fn is_spotify(activity: &Value) -> bool {
    let party = activity
        .pointer("/party/id")
        .and_then(Value::as_str)
        .is_some_and(|id| id.starts_with(SPOTIFY_PARTY));
    let named = activity.get("type").and_then(Value::as_u64) == Some(LISTENING)
        && activity.get("name").and_then(Value::as_str) == Some(SPOTIFY);

    party || named
}

fn has_song(activity: &Value) -> bool {
    activity
        .get("details")
        .and_then(Value::as_str)
        .is_some_and(|details| !details.is_empty())
}

fn presence_owner(presence: &Value) -> Option<Snowflake> {
    presence
        .get("user")
        .and_then(|user| Snowflake::field(user, "id"))
        .or_else(|| Snowflake::field(presence, "user_id"))
}

fn show_in(value: &mut Value, own: Snowflake) {
    match value {
        Value::Object(_) => {
            let owner = presence_owner(value);
            let Some(object) = value.as_object_mut() else {
                return;
            };

            match (owner, object.get_mut("activities")) {
                (Some(owner), Some(Value::Array(activities))) if owner != own => {
                    for activity in activities {
                        if is_spotify(activity) && has_song(activity) {
                            activity[DISPLAY_TYPE] = json!(SHOW_DETAILS);
                        }
                    }
                }

                (_, Some(_)) => {}
                (_, None) => object.values_mut().for_each(|inner| show_in(inner, own)),
            }
        }

        Value::Array(items) => items.iter_mut().for_each(|inner| show_in(inner, own)),
        _ => {}
    }
}

impl Plugin for ShowSongName {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn wants_dispatch(&self, name: &str) -> bool {
        EVENTS.contains(&name)
    }

    fn on_dispatch(&mut self, context: HookContext<'_>, event: &mut Dispatch) -> DispatchFlow {
        if let Some(own) = context.session.user_id {
            show_in(&mut event.data, own);
        }

        DispatchFlow::Forward
    }
}

#[cfg(test)]
mod tests {
    use vibecord_plugin_api::Session;

    use super::*;
    use crate::testing::context;

    fn spotify() -> Value {
        json!({ "type": 2, "name": "Spotify", "details": "Song", "state": "Artist" })
    }

    fn dispatched(name: &str, data: Value) -> Value {
        let session = Session {
            user_id: Some(Snowflake(1)),
            ..Session::default()
        };
        let mut event = Dispatch::new(name, Some(1), data);

        ShowSongName.on_dispatch(context(&session), &mut event);

        event.data
    }

    #[test]
    fn others_spotify_activities_show_their_details() {
        let update = dispatched(
            "PRESENCE_UPDATE",
            json!({ "user": { "id": "2" }, "activities": [spotify()] }),
        );
        let merged = dispatched(
            "READY_SUPPLEMENTAL",
            json!({ "merged_presences": {
                "friends": [{ "user_id": "3", "activities": [spotify()] }],
                "guilds": [[{ "user_id": "4", "activities": [spotify()] }]],
            } }),
        );

        assert_eq!(update["activities"][0]["status_display_type"], json!(2));
        assert_eq!(
            merged["merged_presences"]["friends"][0]["activities"][0]["status_display_type"],
            json!(2)
        );
        assert_eq!(
            merged["merged_presences"]["guilds"][0][0]["activities"][0]["status_display_type"],
            json!(2)
        );
    }

    #[test]
    fn own_and_other_activities_are_left_alone() {
        let own = json!({ "user": { "id": "1" }, "activities": [spotify()] });
        let other = json!({ "user": { "id": "2" }, "activities": [
            { "type": 0, "name": "Game", "details": "Level 1" },
            { "type": 2, "name": "Spotify" },
        ] });
        let odd = json!({ "activities": "none" });

        assert_eq!(dispatched("PRESENCE_UPDATE", own.clone()), own);
        assert_eq!(dispatched("PRESENCE_UPDATE", other.clone()), other);
        assert_eq!(dispatched("PRESENCE_UPDATE", odd.clone()), odd);
    }
}
