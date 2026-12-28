use http::Method;
use serde_json::Value;
use vibecord_plugin_api::{
    ChatCommand, ChatInvocation, ChatOption, ChatOptionKind, CommandReply, Fetch, Fetched,
    HookContext, Invocation, MessageCommand, MessageInvocation, Plugin, PluginMeta,
};

use crate::{encoding::percent_encode, target};

const COMMAND: &str = "song-link";
const APPS_COMMAND: &str = "Song Link";
const URL_OPTION: &str = "url";
const LINKS_TAG: &str = "links";
const TOO_MANY_REQUESTS: u16 = 429;
const NO_SONG: &str = "This message has no link to a music service.";
const SCHEMES: &[&str] = &["https://", "http://"];

const MUSIC_HOSTS: &[&str] = &[
    "open.spotify.com",
    "spotify.link",
    "music.apple.com",
    "itunes.apple.com",
    "youtube.com",
    "www.youtube.com",
    "music.youtube.com",
    "youtu.be",
    "tidal.com",
    "listen.tidal.com",
    "deezer.com",
    "www.deezer.com",
    "soundcloud.com",
    "music.amazon.com",
    "pandora.com",
    "www.pandora.com",
    "song.link",
    "album.link",
];

const PLATFORMS: &[(&str, &str)] = &[
    ("spotify", "Spotify"),
    ("appleMusic", "Apple Music"),
    ("itunes", "iTunes"),
    ("youtube", "YouTube"),
    ("youtubeMusic", "YouTube Music"),
    ("tidal", "Tidal"),
    ("deezer", "Deezer"),
    ("soundcloud", "SoundCloud"),
    ("amazonMusic", "Amazon Music"),
    ("amazonStore", "Amazon"),
    ("pandora", "Pandora"),
    ("bandcamp", "Bandcamp"),
    ("napster", "Napster"),
    ("audiomack", "Audiomack"),
    ("audius", "Audius"),
    ("anghami", "Anghami"),
    ("boomplay", "Boomplay"),
    ("yandex", "Yandex"),
];

static META: PluginMeta = PluginMeta {
    id: "song-link",
    name: "Song Link",
    description: "Adds /song-link and Song Link under Apps: a song's links on other music services, from api.song.link, which gets the link you ask about.",
    authors: &["vibecord"],
    enabled_by_default: false,
    required: false,
    message_commands: &[MessageCommand {
        name: APPS_COMMAND,
        description: "Lists the song's links on other services.",
        icon: None,
    }],
    chat_commands: &[ChatCommand {
        name: COMMAND,
        description: "Find a song on other music services",
        options: &[ChatOption {
            name: URL_OPTION,
            description: "A link to the song or album",
            kind: ChatOptionKind::Text,
            required: true,
        }],
    }],
    settings: &[],
};

pub struct SongLink;

fn host_of(url: &str) -> Option<&str> {
    let rest = SCHEMES.iter().find_map(|scheme| url.strip_prefix(scheme))?;

    rest.split(['/', '?', '#']).next()
}

fn is_music(url: &str) -> bool {
    host_of(url).is_some_and(|host| MUSIC_HOSTS.contains(&host) || host.ends_with(".bandcamp.com"))
}

fn links_in(content: &str) -> impl Iterator<Item = &str> {
    content
        .match_indices("http")
        .map(|(start, _)| {
            let rest = &content[start..];
            let end = rest
                .find(|character: char| {
                    character.is_whitespace() || matches!(character, '<' | '>' | ')' | ']' | '|')
                })
                .unwrap_or(rest.len());

            rest[..end].trim_end_matches(['.', ',', '!', '"', '\'', '*', '_', '~'])
        })
        .filter(|link| host_of(link).is_some())
}

fn song_in(message: &Value) -> Option<&str> {
    let content = message
        .get("content")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let embedded = message
        .get("embeds")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|embed| embed.get("url").and_then(Value::as_str));

    links_in(content)
        .chain(embedded)
        .find(|link| is_music(link))
}

fn lookup(url: &str) -> CommandReply {
    CommandReply::fetching(vec![
        Fetch::web(
            Method::GET,
            format!(
                "https://api.song.link/v1-alpha.1/links?url={}",
                percent_encode(url)
            ),
        )
        .tagged(LINKS_TAG),
    ])
}

fn safe(url: &str) -> bool {
    host_of(url).is_some() && !url.contains(['>', ' ', '\n'])
}

fn title(answer: &Value) -> Option<String> {
    let entity = answer
        .get("entitiesByUniqueId")?
        .get(answer.get("entityUniqueId")?.as_str()?)?;
    let name = entity.get("title")?.as_str()?;

    Some(match entity.get("artistName").and_then(Value::as_str) {
        Some(artist) => format!("**{name}** by {artist}"),
        None => format!("**{name}**"),
    })
}

fn describe(answer: &Value) -> Option<String> {
    let by_platform = answer.get("linksByPlatform")?.as_object()?;
    let links: Vec<String> = PLATFORMS
        .iter()
        .filter_map(|(key, label)| {
            let url = by_platform.get(*key)?.get("url")?.as_str()?;

            safe(url).then(|| format!("[{label}](<{url}>)"))
        })
        .collect();

    if links.is_empty() {
        return None;
    }

    let mut lines: Vec<String> = title(answer).into_iter().collect();

    lines.push(links.join(" · "));

    if let Some(page) = answer
        .get("pageUrl")
        .and_then(Value::as_str)
        .filter(|url| safe(url))
    {
        lines.push(format!("-# <{page}>"));
    }

    Some(lines.join("\n"))
}

impl Plugin for SongLink {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn on_message_command(
        &mut self,
        _context: HookContext<'_>,
        invocation: &MessageInvocation<'_>,
    ) -> CommandReply {
        let Some(message) = invocation.message else {
            return CommandReply::text(target::UNAVAILABLE);
        };

        song_in(message).map_or_else(|| CommandReply::text(NO_SONG), lookup)
    }

    fn on_chat_command(
        &mut self,
        _context: HookContext<'_>,
        invocation: &ChatInvocation<'_>,
    ) -> CommandReply {
        let url = invocation
            .text(URL_OPTION)
            .unwrap_or_default()
            .trim()
            .trim_start_matches('<')
            .trim_end_matches('>');

        if !safe(url) {
            return CommandReply::text("Give an http or https link to a song or album.");
        }

        lookup(url)
    }

    fn on_fetched(
        &mut self,
        _context: HookContext<'_>,
        _invocation: Invocation<'_>,
        fetched: &[Fetched],
    ) -> CommandReply {
        let Some(answer) = Fetched::tagged(fetched, LINKS_TAG) else {
            return CommandReply::text("Song.link was never asked.");
        };

        if answer
            .response()
            .is_some_and(|response| response.status == TOO_MANY_REQUESTS)
        {
            return CommandReply::text("Song.link is turning requests away; try again later.");
        }

        CommandReply::text(
            answer
                .success_json()
                .and_then(|answer| describe(&answer))
                .unwrap_or_else(|| "Song.link knows no other services for this link.".to_owned()),
        )
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use vibecord_plugin_api::{FetchResponse, FetchTarget, Session, Snowflake};

    use super::*;
    use crate::testing::context;

    fn apps(content: &str) -> CommandReply {
        let session = Session::default();
        let message = json!({ "content": content });

        SongLink.on_message_command(
            context(&session),
            &MessageInvocation {
                command: APPS_COMMAND,
                message_id: Snowflake(1),
                channel_id: Snowflake(2),
                guild_id: None,
                message: Some(&message),
            },
        )
    }

    #[test]
    fn the_first_music_link_is_looked_up() {
        let reply =
            apps("see https://example.com/a then <https://open.spotify.com/track/abc?si=1>.");

        assert_eq!(
            reply.fetches[0].target,
            FetchTarget::Web {
                url: "https://api.song.link/v1-alpha.1/links?url=https%3A%2F%2Fopen.spotify.com%2Ftrack%2Fabc%3Fsi%3D1".into()
            }
        );
        assert_eq!(apps("https://example.com/only").content, NO_SONG);
    }

    #[test]
    fn the_command_refuses_what_is_not_a_link() {
        let session = Session::default();
        let options = [(URL_OPTION.to_owned(), json!("spotify song"))];

        let reply = SongLink.on_chat_command(
            context(&session),
            &ChatInvocation {
                command: COMMAND,
                channel_id: Snowflake(2),
                guild_id: None,
                options: &options,
            },
        );

        assert!(reply.fetches.is_empty());
    }

    #[test]
    fn other_services_are_answered() {
        let session = Session::default();
        let body = json!({
            "entityUniqueId": "S",
            "pageUrl": "https://song.link/s/abc",
            "entitiesByUniqueId": { "S": { "title": "Song", "artistName": "Artist" } },
            "linksByPlatform": {
                "deezer": { "url": "https://deezer.com/track/1" },
                "spotify": { "url": "https://open.spotify.com/track/abc" },
                "youtube": { "url": "javascript:alert(1)" },
            },
        });
        let run = |status, body: &Value| {
            SongLink
                .on_fetched(
                    context(&session),
                    Invocation::Chat(ChatInvocation {
                        command: COMMAND,
                        channel_id: Snowflake(2),
                        guild_id: None,
                        options: &[],
                    }),
                    &[Fetched {
                        fetch: Fetch::web(Method::GET, "https://api.song.link/x").tagged(LINKS_TAG),
                        result: Ok(FetchResponse {
                            status,
                            content_type: None,
                            body: body.to_string().into_bytes(),
                        }),
                    }],
                )
                .content
        };

        assert_eq!(
            run(200, &body),
            "**Song** by Artist\n[Spotify](<https://open.spotify.com/track/abc>) · [Deezer](<https://deezer.com/track/1>)\n-# <https://song.link/s/abc>"
        );
        assert!(run(429, &body).contains("turning requests away"));
        assert_eq!(
            run(200, &json!({})),
            "Song.link knows no other services for this link."
        );
    }
}
