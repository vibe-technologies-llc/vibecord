use http::Method;
use serde_json::json;
use vibecord_plugin_api::{
    ChatCommand, ChatInvocation, ChatOption, ChatOptionKind, CommandReply, Fetch, Fetched,
    HookContext, Invocation, Plugin, PluginMeta, PluginSettings, SettingKind, SettingSpec,
    Snowflake,
};
use vibecord_surface::{MediaHosts, Surface};

use crate::{
    avatar,
    raster::{self, Rgba},
};

const PETPET: &str = "petpet";
const USER: &str = "user";
const DELAY: &str = "delay";
const SIZE: &str = "size";
const USER_TAG: &str = "user";
const AVATAR_TAG: &str = "avatar";
const SEND_TAG: &str = "send";
const FRAME_TAG: &str = "frame";
const FRAMES: usize = 10;
const DEFAULT_FRAMES_URL: &str = "https://raw.githubusercontent.com/VenPlugs/petpet/main/frames";
const DEFAULT_DELAY_MS: i64 = 20;
const DEFAULT_SIZE: i64 = 128;
const SIZES: std::ops::RangeInclusive<i64> = 32..=512;
const AVATAR_SIZE: u32 = 256;
const FILE_NAME: &str = "petpet.gif";
const BOUNDARY_LENGTH: usize = 32;

static META: PluginMeta = PluginMeta {
    id: "petpet",
    name: "Petpet",
    description: "Adds /petpet, which sends a GIF of someone's avatar being petted. The hand frames come from GitHub (raw.githubusercontent.com).",
    authors: &["vibecord"],
    enabled_by_default: false,
    message_commands: &[],
    chat_commands: &[ChatCommand {
        name: PETPET,
        description: "Pet someone's avatar and send it as a GIF",
        options: &[
            ChatOption {
                name: USER,
                description: "Whose avatar to pet; yours when left out",
                kind: ChatOptionKind::User,
                required: false,
            },
            ChatOption {
                name: DELAY,
                description: "Milliseconds per frame (20 by default)",
                kind: ChatOptionKind::Integer,
                required: false,
            },
            ChatOption {
                name: SIZE,
                description: "Width and height in pixels, 32 to 512 (128 by default)",
                kind: ChatOptionKind::Integer,
                required: false,
            },
        ],
    }],
    settings: &[SettingSpec {
        key: "frames_url",
        description: "Where the hand frames pet0.gif to pet9.gif are.",
        kind: SettingKind::Text {
            default: DEFAULT_FRAMES_URL,
        },
    }],
};

pub struct Petpet {
    media: MediaHosts,
    frames_url: String,
}

fn fetched_bytes<'a>(fetched: &'a [Fetched], tag: &str) -> Option<&'a [u8]> {
    Fetched::tagged(fetched, tag)?
        .response()
        .filter(|response| response.is_success())
        .map(|response| response.body.as_slice())
}

fn compose(avatar: &Rgba, hands: &[Rgba], size: usize) -> Vec<Rgba> {
    let side = size as f32;

    (0..FRAMES)
        .map(|index| {
            let squish = if index < FRAMES / 2 {
                index
            } else {
                FRAMES - index
            } as f32;
            let width = 0.8 + squish * 0.02;
            let height = 0.8 - squish * 0.05;
            let left = (1.0 - width) * 0.5 + 0.1;
            let top = 1.0 - height - 0.08;
            let mut canvas = Rgba::transparent(size, size);

            canvas.draw(
                &avatar.resized((width * side) as usize, (height * side) as usize),
                (left * side) as isize,
                (top * side) as isize,
            );
            canvas.draw(&hands[index].resized(size, size), 0, 0);
            canvas
        })
        .collect()
}

fn multipart(boundary: &str, gif: &[u8]) -> Vec<u8> {
    let payload = json!({
        "content": "",
        "attachments": [{ "id": 0, "filename": FILE_NAME }],
    });
    let mut body = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"payload_json\"\r\nContent-Type: application/json\r\n\r\n{payload}\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"files[0]\"; filename=\"{FILE_NAME}\"\r\nContent-Type: image/gif\r\n\r\n"
    )
    .into_bytes();

    body.extend_from_slice(gif);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    body
}

impl Petpet {
    pub fn new(surface: &Surface) -> Self {
        Self {
            media: surface.media.clone(),
            frames_url: DEFAULT_FRAMES_URL.to_owned(),
        }
    }

    fn frame_fetches(&self) -> Vec<Fetch> {
        (0..FRAMES)
            .map(|index| {
                Fetch::web(
                    Method::GET,
                    format!("{}/pet{index}.gif", self.frames_url.trim_end_matches('/')),
                )
                .tagged(format!("{FRAME_TAG}{index}"))
            })
            .collect()
    }

    fn render(
        &self,
        invocation: &ChatInvocation<'_>,
        fetched: &[Fetched],
    ) -> Result<Vec<u8>, &'static str> {
        let avatar = fetched_bytes(fetched, AVATAR_TAG)
            .and_then(raster::decode_png)
            .ok_or("The avatar could not be downloaded or read.")?;
        let hands: Vec<Rgba> = (0..FRAMES)
            .filter_map(|index| {
                fetched_bytes(fetched, &format!("{FRAME_TAG}{index}"))
                    .and_then(raster::decode_gif_first_frame)
            })
            .collect();

        if hands.len() != FRAMES {
            return Err("The hand frames could not be downloaded or read.");
        }

        let size = invocation
            .integer(SIZE)
            .unwrap_or(DEFAULT_SIZE)
            .clamp(*SIZES.start(), *SIZES.end()) as usize;
        let delay = invocation
            .integer(DELAY)
            .unwrap_or(DEFAULT_DELAY_MS)
            .clamp(20, 10_000);
        let centiseconds = u16::try_from(delay / 10).unwrap_or(u16::MAX);

        raster::encode_gif(&compose(&avatar, &hands, size), centiseconds)
            .ok_or("Making the GIF failed.")
    }
}

impl Plugin for Petpet {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn configure(&mut self, settings: &PluginSettings) {
        self.frames_url = settings.text("frames_url").trim().to_owned();
    }

    fn on_chat_command(
        &mut self,
        context: HookContext<'_>,
        invocation: &ChatInvocation<'_>,
    ) -> CommandReply {
        let Some(user) = invocation.user(USER).or(context.session.user_id) else {
            return CommandReply::text("Pick someone to pet.");
        };

        CommandReply::fetching(vec![
            Fetch::discord(Method::GET, format!("/users/{user}")).tagged(USER_TAG),
        ])
    }

    fn on_fetched(
        &mut self,
        _context: HookContext<'_>,
        invocation: Invocation<'_>,
        fetched: &[Fetched],
    ) -> CommandReply {
        let Invocation::Chat(invocation) = invocation else {
            return CommandReply::text("Petpet only runs as /petpet.");
        };

        if let Some(sent) = Fetched::tagged(fetched, SEND_TAG) {
            return CommandReply::text(match sent.response() {
                Some(response) if response.is_success() => "Sent.".to_owned(),
                Some(response) => format!("Discord refused the GIF (HTTP {}).", response.status),
                None => "Sending the GIF failed.".to_owned(),
            });
        }

        if Fetched::tagged(fetched, AVATAR_TAG).is_some() {
            return match self.render(&invocation, fetched) {
                Ok(gif) => {
                    let boundary: String = (0..BOUNDARY_LENGTH)
                        .map(|_| fastrand::alphanumeric())
                        .collect();

                    CommandReply::fetching(vec![
                        Fetch::discord(
                            Method::POST,
                            format!("/channels/{}/messages", invocation.channel_id),
                        )
                        .bytes(
                            format!("multipart/form-data; boundary={boundary}"),
                            multipart(&boundary, &gif),
                        )
                        .tagged(SEND_TAG),
                    ])
                }
                Err(reason) => CommandReply::text(reason),
            };
        }

        let Some(user) = Fetched::tagged(fetched, USER_TAG)
            .and_then(Fetched::response)
            .filter(|response| response.is_success())
            .and_then(|response| response.json())
        else {
            return CommandReply::text("Discord did not send that user.");
        };
        let Some(id) = Snowflake::field(&user, "id") else {
            return CommandReply::text("Discord did not send that user.");
        };

        let mut fetches = vec![
            Fetch::web(
                Method::GET,
                avatar::still_avatar(&self.media, &user, id, AVATAR_SIZE),
            )
            .tagged(AVATAR_TAG),
        ];

        fetches.extend(self.frame_fetches());

        CommandReply::fetching(fetches)
    }
}

#[cfg(test)]
mod tests {
    use vibecord_plugin_api::{FetchResponse, FetchTarget, Session};

    use super::*;
    use crate::{
        raster::tests::{png_of, solid},
        testing::context,
    };

    fn answered(fetch: &Fetch, body: Vec<u8>) -> Fetched {
        Fetched {
            fetch: fetch.clone(),
            result: Ok(FetchResponse {
                status: 200,
                content_type: None,
                body,
            }),
        }
    }

    fn gif_shape(bytes: &[u8]) -> (usize, u16, u16) {
        let mut decoder = gif::DecodeOptions::new().read_info(bytes).unwrap();

        let size = (decoder.width(), decoder.height());
        let mut frames = 0;

        while decoder.read_next_frame().unwrap().is_some() {
            frames += 1;
        }

        (frames, size.0, size.1)
    }

    #[test]
    fn a_petted_avatar_is_sent_as_a_gif() {
        let session = Session {
            user_id: Some(Snowflake(7)),
            ..Session::default()
        };
        let options = [(SIZE.to_owned(), json!(40))];
        let invocation = ChatInvocation {
            command: PETPET,
            channel_id: Snowflake(5),
            guild_id: None,
            options: &options,
        };
        let mut plugin = Petpet::new(&Surface::default());

        let first = plugin.on_chat_command(context(&session), &invocation);

        assert_eq!(
            first.fetches[0].target,
            FetchTarget::Discord {
                route: "/users/7".into()
            }
        );

        let user = json!({ "id": "7", "username": "me", "avatar": "a_abc" });
        let second = plugin.on_fetched(
            context(&session),
            Invocation::Chat(invocation),
            &[answered(&first.fetches[0], user.to_string().into_bytes())],
        );

        assert_eq!(
            second.fetches[0].target,
            FetchTarget::Web {
                url: "https://cdn.discordapp.com/avatars/7/a_abc.png?size=256".into()
            }
        );
        assert_eq!(
            second.fetches[10].target,
            FetchTarget::Web {
                url: format!("{DEFAULT_FRAMES_URL}/pet9.gif")
            }
        );

        let hand = raster::encode_gif(&[solid(8, 8, [0, 0, 0, 0])], 2).unwrap();
        let mut downloads = vec![answered(
            &second.fetches[0],
            png_of(&solid(16, 16, [250, 200, 0, 255])),
        )];

        downloads.extend(
            second.fetches[1..]
                .iter()
                .map(|fetch| answered(fetch, hand.clone())),
        );

        let third = plugin.on_fetched(context(&session), Invocation::Chat(invocation), &downloads);
        let send = &third.fetches[0];
        let raw = send.raw.as_ref().unwrap();
        let boundary = raw
            .content_type
            .strip_prefix("multipart/form-data; boundary=")
            .unwrap();
        let text = String::from_utf8_lossy(&raw.data);

        assert_eq!(send.method, Method::POST);
        assert_eq!(
            send.target,
            FetchTarget::Discord {
                route: "/channels/5/messages".into()
            }
        );
        assert!(text.starts_with(&format!("--{boundary}\r\n")));
        assert!(text.contains("filename=\"petpet.gif\"\r\nContent-Type: image/gif\r\n\r\nGIF89a"));
        assert!(text.ends_with(&format!("--{boundary}--\r\n")));

        let gif_start = raw
            .data
            .windows(6)
            .position(|window| window == b"GIF89a")
            .unwrap();

        assert_eq!(gif_shape(&raw.data[gif_start..]), (FRAMES, 40, 40));

        let done = plugin.on_fetched(
            context(&session),
            Invocation::Chat(invocation),
            &[answered(send, b"{}".to_vec())],
        );

        assert_eq!(done.content, "Sent.");
    }
}
