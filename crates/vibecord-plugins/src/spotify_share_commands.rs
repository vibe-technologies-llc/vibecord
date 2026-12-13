use http::Method;
use serde_json::{Value, json};
use vibecord_plugin_api::{
    ChatCommand, ChatInvocation, CommandReply, Dispatch, DispatchFlow, Fetch, Fetched,
    GatewayCommand, HookContext, Invocation, Opcode, Plugin, PluginMeta, SendFlow,
};

const TRACK: &str = "track";
const ALBUM: &str = "album";
const ARTIST: &str = "artist";
const SEND_TAG: &str = "send";
const OPEN_SPOTIFY: &str = "https://open.spotify.com";
const SPOTIFY_PARTY_PREFIX: &str = "spotify:";
const SPOTIFY_NAME: &str = "Spotify";
const LISTENING: u64 = 2;
const NOTHING_PLAYING: &str =
    "Discord has not reported anything playing on Spotify since vibecord started.";

static META: PluginMeta = PluginMeta {
    id: "spotify-share-commands",
    name: "Spotify Share Commands",
    description: "Adds /track, /album and /artist, which send a link to what you are playing on Spotify.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[],
    chat_commands: &[
        ChatCommand {
            name: TRACK,
            description: "Send the Spotify track you are listening to",
            options: &[],
        },
        ChatCommand {
            name: ALBUM,
            description: "Send the album of the Spotify track you are listening to",
            options: &[],
        },
        ChatCommand {
            name: ARTIST,
            description: "Send the artist of the Spotify track you are listening to",
            options: &[],
        },
    ],
    settings: &[],
};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Playing {
    track: Option<String>,
    album: Option<String>,
    artist: Option<String>,
}

fn is_spotify(activity: &Value) -> bool {
    let party = activity
        .get("party")
        .and_then(|party| party.get("id"))
        .and_then(Value::as_str)
        .is_some_and(|id| id.starts_with(SPOTIFY_PARTY_PREFIX));
    let named = activity.get("name").and_then(Value::as_str) == Some(SPOTIFY_NAME)
        && activity.get("type").and_then(Value::as_u64) == Some(LISTENING);

    party || named
}

fn playing_in(activities: &[Value]) -> Option<Playing> {
    let activity = activities.iter().find(|activity| is_spotify(activity))?;
    let text = |value: Option<&Value>| {
        value
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
            .map(str::to_owned)
    };
    let metadata = activity.get("metadata");

    Some(Playing {
        track: text(activity.get("sync_id")),
        album: text(metadata.and_then(|metadata| metadata.get("album_id"))),
        artist: text(
            metadata
                .and_then(|metadata| metadata.get("artist_ids"))
                .and_then(|ids| ids.get(0)),
        ),
    })
}

#[derive(Default)]
pub struct SpotifyShareCommands {
    playing: Option<Playing>,
}

impl SpotifyShareCommands {
    fn link(&self, command: &str) -> Result<String, &'static str> {
        let playing = self.playing.as_ref().ok_or(NOTHING_PLAYING)?;

        let (kind, id) = match command {
            TRACK => ("track", &playing.track),
            ALBUM => ("album", &playing.album),
            _ => ("artist", &playing.artist),
        };

        id.as_ref()
            .map(|id| format!("{OPEN_SPOTIFY}/{kind}/{id}"))
            .ok_or("Spotify did not say which one this is for what is playing.")
    }
}

impl Plugin for SpotifyShareCommands {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn wants_command(&self, op: Opcode) -> bool {
        op == Opcode::IDENTIFY || op == Opcode::PRESENCE_UPDATE
    }

    fn on_command(&mut self, _context: HookContext<'_>, command: &mut GatewayCommand) -> SendFlow {
        let presence = if command.op == Opcode::IDENTIFY {
            command.data.get("presence")
        } else {
            Some(&command.data)
        };

        if let Some(activities) = presence
            .and_then(|presence| presence.get("activities"))
            .and_then(Value::as_array)
        {
            self.playing = playing_in(activities);
        }

        SendFlow::Forward
    }

    fn wants_dispatch(&self, name: &str) -> bool {
        name == "SESSIONS_REPLACE"
    }

    fn on_dispatch(&mut self, _context: HookContext<'_>, event: &mut Dispatch) -> DispatchFlow {
        let activities: Vec<Value> = event
            .data
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|session| session.get("activities").and_then(Value::as_array))
            .flatten()
            .cloned()
            .collect();

        self.playing = playing_in(&activities);

        DispatchFlow::Forward
    }

    fn on_chat_command(
        &mut self,
        _context: HookContext<'_>,
        invocation: &ChatInvocation<'_>,
    ) -> CommandReply {
        match self.link(invocation.command) {
            Ok(link) => CommandReply::fetching(vec![
                Fetch::discord(
                    Method::POST,
                    format!("/channels/{}/messages", invocation.channel_id),
                )
                .json(json!({ "content": link }))
                .tagged(SEND_TAG),
            ]),
            Err(reason) => CommandReply::text(reason),
        }
    }

    fn on_fetched(
        &mut self,
        _context: HookContext<'_>,
        _invocation: Invocation<'_>,
        fetched: &[Fetched],
    ) -> CommandReply {
        let Some(result) = Fetched::tagged(fetched, SEND_TAG).map(|fetched| &fetched.result) else {
            return CommandReply::text("The link was never sent.");
        };

        match result {
            Ok(response) if response.is_success() => CommandReply::quiet(),
            Ok(response) => CommandReply::text(format!(
                "Discord refused the message (HTTP {}).",
                response.status
            )),
            Err(error) => CommandReply::text(format!("Sending the link failed: {error}.")),
        }
    }
}

#[cfg(test)]
mod tests {
    use vibecord_plugin_api::{FetchTarget, Session, Snowflake};

    use super::*;
    use crate::testing::context;

    fn spotify() -> Value {
        json!({
            "type": 2,
            "name": "Spotify",
            "sync_id": "TRACK1",
            "party": { "id": "spotify:42" },
            "metadata": { "album_id": "ALBUM1", "artist_ids": ["ARTIST1", "ARTIST2"] },
        })
    }

    fn run(plugin: &mut SpotifyShareCommands, command: &str) -> CommandReply {
        let session = Session::default();

        plugin.on_chat_command(
            context(&session),
            &ChatInvocation {
                command,
                channel_id: Snowflake(50),
                guild_id: None,
                options: &[],
            },
        )
    }

    #[test]
    fn the_client_presence_says_what_plays() {
        let session = Session::default();
        let mut plugin = SpotifyShareCommands::default();

        assert_eq!(run(&mut plugin, TRACK).content, NOTHING_PLAYING);

        let mut update = GatewayCommand {
            op: Opcode::PRESENCE_UPDATE,
            data: json!({ "activities": [{ "type": 4, "name": "Custom Status" }, spotify()] }),
        };

        plugin.on_command(context(&session), &mut update);

        let track = run(&mut plugin, TRACK);

        assert_eq!(
            track.fetches[0].target,
            FetchTarget::Discord {
                route: "/channels/50/messages".into()
            }
        );
        assert_eq!(
            track.fetches[0].body,
            Some(json!({ "content": "https://open.spotify.com/track/TRACK1" }))
        );
        assert_eq!(
            run(&mut plugin, ALBUM).fetches[0].body,
            Some(json!({ "content": "https://open.spotify.com/album/ALBUM1" }))
        );
        assert_eq!(
            run(&mut plugin, ARTIST).fetches[0].body,
            Some(json!({ "content": "https://open.spotify.com/artist/ARTIST1" }))
        );

        let mut stopped = GatewayCommand {
            op: Opcode::PRESENCE_UPDATE,
            data: json!({ "activities": [] }),
        };

        plugin.on_command(context(&session), &mut stopped);

        assert_eq!(run(&mut plugin, TRACK).content, NOTHING_PLAYING);
    }

    #[test]
    fn sessions_from_other_devices_count_too() {
        let session = Session::default();
        let mut plugin = SpotifyShareCommands::default();
        let mut sessions = Dispatch::new(
            "SESSIONS_REPLACE",
            Some(3),
            json!([
                { "session_id": "a", "activities": [] },
                { "session_id": "b", "activities": [spotify()] },
            ]),
        );

        assert!(plugin.wants_dispatch("SESSIONS_REPLACE"));

        plugin.on_dispatch(context(&session), &mut sessions);

        assert!(run(&mut plugin, TRACK).is_deferred());
    }
}
