use std::{
    fs::File,
    io::{self, Read},
    path::Path,
};

use memchr::memmem::Finder;
#[cfg(unix)]
use vibecord_inject::{FINGERPRINT_TAG, InjectReport};
use vibecord_surface::Surface;

#[cfg(unix)]
use crate::{
    autostart::{self, AutostartState},
    crash_guard::CrashGuard,
    install::{self, EntryState},
    launch,
    phoenix::Install,
    trust,
};
use crate::{config::Config, paths::Paths, phoenix};

const SCAN_CHUNK: usize = 8 * 1024 * 1024;
#[cfg(unix)]
const ELF_MAGIC: &[u8] = b"\x7fELF";
#[cfg(unix)]
const SETUID_BITS: u32 = 0o6000;
#[cfg(unix)]
const TRANSPORT: &[&[u8]] = &[
    b"getaddrinfo",
    b"\0connect\0",
    b"hickory-proto",
    b"SSL_CERT_FILE",
];
#[cfg(windows)]
const TRANSPORT: &[&[u8]] = &[
    b"proxy-server",
    b"proxy-se",
    b"y-server",
    b"proxy settings",
    b"CertGetCertificateChain",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    Pass,
    Warn,
    Fail,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Finding {
    pub probe: &'static str,
    pub verdict: Verdict,
    pub detail: String,
}

impl Finding {
    fn new(probe: &'static str, verdict: Verdict, detail: impl Into<String>) -> Self {
        Self {
            probe,
            verdict,
            detail: detail.into(),
        }
    }
}

fn scan(path: &Path, needles: &[&[u8]]) -> io::Result<Vec<bool>> {
    let finders: Vec<Finder<'_>> = needles.iter().map(Finder::new).collect();
    let overlap = needles
        .iter()
        .map(|needle| needle.len())
        .max()
        .unwrap_or(1)
        .saturating_sub(1);

    let mut found = vec![false; needles.len()];
    let mut buffer = vec![0; SCAN_CHUNK + overlap];
    let mut carried = 0;
    let mut file = File::open(path)?;

    loop {
        let read = file.read(&mut buffer[carried..])?;

        if read == 0 {
            return Ok(found);
        }

        let filled = carried + read;

        for (index, finder) in finders.iter().enumerate() {
            if !found[index] && finder.find(&buffer[..filled]).is_some() {
                found[index] = true;
            }
        }

        if found.iter().all(|hit| *hit) {
            return Ok(found);
        }

        carried = overlap.min(filled);
        buffer.copy_within(filled - carried..filled, 0);
    }
}

#[cfg(unix)]
fn is_elf(path: &Path) -> bool {
    let mut magic = [0; 4];
    File::open(path)
        .and_then(|mut file| file.read_exact(&mut magic))
        .is_ok()
        && magic == ELF_MAGIC
}

#[cfg(windows)]
fn is_windows_client(path: &Path) -> bool {
    use std::io::{Seek, SeekFrom};

    let Ok(mut file) = File::open(path) else {
        return false;
    };
    let mut header = [0; 64];

    if file.read_exact(&mut header).is_err() || &header[..2] != b"MZ" {
        return false;
    }

    let offset = u32::from_le_bytes([header[60], header[61], header[62], header[63]]);
    let mut signature = [0; 4];

    file.seek(SeekFrom::Start(u64::from(offset)))
        .and_then(|_| file.read_exact(&mut signature))
        .is_ok()
        && &signature == b"PE\0\0"
}

const APP_NEEDLES: &[&[u8]] = &[
    b"/application-command-index",
    b"INTERACTION_SUCCESS",
    b"INTERACTION_MODAL_CREATE",
];
const ANSI_NEEDLE: &[u8] = b"ansi-red";
const UPLOAD_NEEDLES: &[&[u8]] = &[b"upload_url", b"uploaded_filename"];
const IMAGE_NEEDLES: &[&[u8]] = &[b"&height=", b"format=webp"];
const PROFILE_NEEDLES: &[&[u8]] = &[
    b"with_mutual_guilds",
    b"theme_colors",
    b"profile_effect",
    b"pronouns",
];
const SPAMMER_NEEDLE: &[u8] = b"JUMP_REJECTED_SPAM_TITLE";
const SILENT_NEEDLE: &[u8] = b"SUPPRESS_NOTIFICATIONS";
const SPOILER_NEEDLES: &[&[u8]] = &[b"SPOILER_", b"IS_SPOILER"];
const GREET_NEEDLES: &[&[u8]] = &[b"/greet", b"sticker_ids"];
const FILTER_NEEDLES: &[&[u8]] = &[
    b"user_ignored",
    b"user_guild_settings_version",
    b"channel_overrides",
    b"mute_config",
];
const GIF_ROUTES: &[&[u8]] = &[b"/gifs/search", b"/gifs/suggest"];
const GIF_NEEDLES: &[&[u8]] = &[b"trending-gifs", b"/gifs/select", b"media_format"];
const IMMEDIATE: usize = 8;
const HALF_IMMEDIATE: usize = 4;
const REPLY_NEEDLES: &[&[u8]] = &[b"REPLY_QUOTE_MESSAGE_NOT_LOADED", b"referenced_message"];
const MENTION_NEEDLE: &[u8] = b"UNKNOWN_USER_MENTION_PLACEHOLDER";
const BANNER_NEEDLES: &[&[u8]] = &[b"/banners", b".png?size="];
const AVATAR_NEEDLES: &[&[u8]] = &[b"/avatars/", b".png?size="];
const DECORATION_NEEDLES: &[&[u8]] = &[b"/avatar-decoration-presets/", b"avatar_decoration_data"];
const BADGE_NEEDLES: &[&[u8]] = &[b"/badge-icons/"];
const WEB_SEARCH_NEEDLES: &[&[u8]] = &[b"SEARCH_WITH_GOOGLE", b"https://www.google.com/search?q="];
const PLATFORM_NEEDLES: &[&[u8]] = &[b"client_status", b"GUILD_MEMBER_LIST_UPDATE"];
const MESSAGE_LATENCY_NEEDLES: &[&[u8]] = &[b"MESSAGE_CREATE", b"nonce"];
const MEMBER_COUNTS_NEEDLES: &[&[u8]] = &[
    b"online_count",
    b"member_count",
    b"approximate_member_count",
    b"approximate_presence_count",
    b"GUILD_MEMBER_LIST_UPDATE",
    b"GUILD_MEMBER_ADD",
    b"GUILD_MEMBER_REMOVE",
];
const CHANNEL_TYPING_NEEDLES: &[&[u8]] = &[b"TYPING_START", b"USER_GUILD_SETTINGS_UPDATE"];
const ROLE_NEEDLES: &[&[u8]] = &[b"merged_members", b"GUILD_MEMBER_UPDATE"];
const AGE_GATE_NEEDLES: &[&[u8]] = &[b"nsfw_allowed", b"age_verification_status"];
const STREAM_PREVIEW_NEEDLES: &[&[u8]] = &[b"/streams/", b"stream_preview_image"];
#[cfg(unix)]
const BIND_NEEDLE: &[u8] = b"\0bind\0";
#[cfg(unix)]
const HAND_OFF_NEEDLES: &[&[u8]] = &[b"app.port", b"bad token"];
#[cfg(unix)]
const SELF_RESTART_NEEDLES: &[&[u8]] = &[b"--phoenix-linux-relaunch"];
const QUEST_NEEDLES: &[&[u8]] = &[
    b"/quests/@me",
    b"/quests/get-decisions",
    b"excluded_quests",
    b"batch_ttl_seconds",
    b"quest_name",
    b"rewards_config",
    b"task_config_v2",
    b"join_operator",
    b"claimed_at",
    b"video-progress",
    b"heartbeat",
    b"proxy-tickets",
    b"oauth2/tokens",
    b"oauth2/authorize",
    b"discordsays.com",
    b"traffic_metadata_sealed",
    b"stack_trace",
    b"/users/@me/connections",
    b"connected_accounts",
    b"USER_CONNECTIONS_UPDATE",
];

fn immediate_pieces(text: &[u8]) -> Option<Vec<Vec<u8>>> {
    let head = text.get(..IMMEDIATE)?.to_vec();

    let tail = match text.len() {
        len if len == IMMEDIATE + HALF_IMMEDIATE => {
            [&[IMMEDIATE as u8][..], &text[IMMEDIATE..]].concat()
        }

        len if len > IMMEDIATE + HALF_IMMEDIATE && len <= 2 * IMMEDIATE => {
            text[len - IMMEDIATE..].to_vec()
        }

        _ => return None,
    };

    Some(vec![head, tail])
}

fn probe_binary(
    binary: &Path,
    surface: &Surface,
    mod_fields: &[String],
    findings: &mut Vec<Finding>,
) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        match std::fs::metadata(binary) {
            Ok(metadata) if metadata.permissions().mode() & SETUID_BITS != 0 => {
                findings.push(Finding::new(
                    "preload",
                    Verdict::Fail,
                    format!(
                        "{} is setuid/setgid, so the dynamic loader ignores LD_PRELOAD",
                        binary.display()
                    ),
                ))
            }

            Ok(_) => findings.push(Finding::new(
                "preload",
                Verdict::Pass,
                "binary is not setuid, LD_PRELOAD applies",
            )),
            Err(error) => findings.push(Finding::new(
                "preload",
                Verdict::Fail,
                format!("cannot stat {}: {error}", binary.display()),
            )),
        }
    }

    let compression_names: Vec<&[u8]> = surface.compressions.keys().map(String::as_bytes).collect();
    #[cfg(unix)]
    let socket_prefix = surface.local_rpc.socket_prefix.as_bytes();

    let gif_route_pieces: Vec<Vec<u8>> = GIF_ROUTES
        .iter()
        .filter_map(|route| immediate_pieces(route))
        .flatten()
        .collect();

    let mut needles = TRANSPORT.to_vec();

    needles.extend(APP_NEEDLES);
    needles.push(ANSI_NEEDLE);
    needles.extend(UPLOAD_NEEDLES);
    needles.extend(QUEST_NEEDLES);
    needles.extend(IMAGE_NEEDLES);
    #[cfg(unix)]
    needles.extend(HAND_OFF_NEEDLES);
    #[cfg(unix)]
    needles.extend(SELF_RESTART_NEEDLES);
    needles.extend(PROFILE_NEEDLES);
    needles.push(SPAMMER_NEEDLE);
    needles.push(SILENT_NEEDLE);
    needles.extend(SPOILER_NEEDLES);
    needles.extend(GREET_NEEDLES);
    needles.extend(FILTER_NEEDLES);
    needles.extend(STREAM_PREVIEW_NEEDLES);
    needles.extend(AGE_GATE_NEEDLES);
    needles.extend(GIF_ROUTES);
    needles.extend(gif_route_pieces.iter().map(Vec::as_slice));
    needles.extend(GIF_NEEDLES);
    needles.extend(REPLY_NEEDLES);
    needles.push(MENTION_NEEDLE);
    needles.extend(BANNER_NEEDLES);
    needles.extend(AVATAR_NEEDLES);
    needles.extend(DECORATION_NEEDLES);
    needles.extend(BADGE_NEEDLES);
    needles.extend(WEB_SEARCH_NEEDLES);
    needles.extend(PLATFORM_NEEDLES);
    needles.extend(MESSAGE_LATENCY_NEEDLES);
    needles.extend(MEMBER_COUNTS_NEEDLES);
    needles.extend(CHANNEL_TYPING_NEEDLES);
    needles.extend(ROLE_NEEDLES);
    #[cfg(unix)]
    needles.extend([BIND_NEEDLE, socket_prefix]);

    needles.extend(&compression_names);
    needles.extend(mod_fields.iter().map(String::as_bytes));

    let found = match scan(binary, &needles) {
        Ok(found) => found,

        Err(error) => {
            findings.push(Finding::new(
                "binary",
                Verdict::Fail,
                format!("cannot read {}: {error}", binary.display()),
            ));
            return;
        }
    };

    let has = |needle: &[u8]| {
        needles
            .iter()
            .zip(&found)
            .any(|(candidate, hit)| *hit && *candidate == needle)
    };

    #[cfg(unix)]
    findings.push(match (has(b"getaddrinfo") && has(b"\0connect\0"), has(b"hickory-proto")) {
        (true, false) => Finding::new("dns", Verdict::Pass, "client resolves through libc getaddrinfo and connects through libc connect"),
        (true, true) => Finding::new(
            "dns",
            Verdict::Warn,
            "client imports getaddrinfo but also carries its own resolver (hickory); some lookups may bypass the shim",
        ),
        (false, _) => Finding::new(
            "dns",
            Verdict::Fail,
            "client no longer imports getaddrinfo/connect from libc; the LD_PRELOAD shim cannot redirect it",
        ),
    });

    #[cfg(unix)]
    findings.push(if has(b"SSL_CERT_FILE") {
        Finding::new("trust", Verdict::Pass, "client reads SSL_CERT_FILE, so the vibecord authority can be trusted per launch")
    } else {
        Finding::new(
            "trust",
            Verdict::Fail,
            "client no longer mentions SSL_CERT_FILE; it may pin its own roots and reject the vibecord authority",
        )
    });

    #[cfg(unix)]
    findings.push(if has(BIND_NEEDLE) && has(socket_prefix) {
        Finding::new(
            "local-rpc",
            Verdict::Pass,
            "client binds its local RPC server through libc, which No RPC refuses",
        )
    } else {
        Finding::new(
            "local-rpc",
            Verdict::Warn,
            "cannot confirm how the client opens its local RPC server, so No RPC may not close it; `[surface.local_rpc]` names its sockets and ports",
        )
    });

    #[cfg(windows)]
    {
        let proxy = has(b"proxy-server") || (has(b"proxy-se") && has(b"y-server"));

        findings.push(if proxy && has(b"proxy settings") {
            Finding::new(
                "proxy",
                Verdict::Pass,
                "client contains the --proxy-server option",
            )
        } else {
            Finding::new(
                "proxy",
                Verdict::Warn,
                "cannot confirm --proxy-server support. Phoenix may ignore the local proxy",
            )
        });

        findings.push(if has(b"CertGetCertificateChain") {
            Finding::new(
                "trust",
                Verdict::Pass,
                "client uses Windows chain validation. Run with --temporary-trust to request user-wide trust for this launch",
            )
        } else {
            Finding::new(
                "trust",
                Verdict::Warn,
                "cannot confirm that this client uses Windows certificate validation",
            )
        });
    }

    let known: Vec<String> = compression_names
        .iter()
        .filter(|name| has(name))
        .map(|name| String::from_utf8_lossy(name).into_owned())
        .collect();

    let missing_fields: Vec<&str> = mod_fields
        .iter()
        .filter(|field| !has(field.as_bytes()))
        .map(String::as_str)
        .collect();

    if !mod_fields.is_empty() {
        findings.push(if missing_fields.is_empty() {
            Finding::new("mod-flag", Verdict::Pass, format!("client mod flags still named {}", mod_fields.join(", ")))
        } else {
            Finding::new(
                "mod-flag",
                Verdict::Warn,
                format!(
                    "client no longer mentions {}; if it reports mods under a new name, add it to `plugins.hide-client-mods.fields`",
                    missing_fields.join(", ")
                ),
            )
        });
    }

    let missing_app: Vec<String> = APP_NEEDLES
        .iter()
        .filter(|needle| !has(needle))
        .map(|needle| String::from_utf8_lossy(needle).into_owned())
        .collect();

    findings.push(if missing_app.is_empty() {
        Finding::new(
            "app",
            Verdict::Pass,
            "client loads the user command index and handles interaction events, so /vibecord and the Apps menu entries can work",
        )
    } else {
        Finding::new(
            "app",
            Verdict::Warn,
            format!(
                "client no longer mentions {}; the /vibecord panel and plugin entries in the Apps menu may not appear or answer",
                missing_app.join(", ")
            ),
        )
    });

    findings.push(if has(ANSI_NEEDLE) {
        Finding::new("ansi", Verdict::Pass, "client carries ANSI colours for code blocks, so Message Logger can draw deleted messages red")
    } else {
        Finding::new(
            "ansi",
            Verdict::Warn,
            "client no longer carries ANSI code-block colours; set `plugins.message-logger.deleted_style = \"subtext\"` if deleted messages show escape codes",
        )
    });

    findings.push(if UPLOAD_NEEDLES.iter().all(|needle| has(needle)) {
        Finding::new(
            "upload",
            Verdict::Pass,
            "client uploads files through upload URLs and sends messages with files as JSON, so message plugins and Anonymise File Names see them",
        )
    } else {
        Finding::new(
            "upload",
            Verdict::Warn,
            "client no longer mentions upload_url and uploaded_filename; it may send messages with files as multipart, which plugins skip, so Anonymise File Names would leave names untouched",
        )
    });

    findings.push(if IMAGE_NEEDLES.iter().all(|needle| has(needle)) {
        Finding::new(
            "images",
            Verdict::Pass,
            "client asks the media proxy for resized webp copies, which Original Images turns into full-size requests",
        )
    } else {
        Finding::new(
            "images",
            Verdict::Warn,
            "client no longer mentions `&height=` and `format=webp`; it may size images another way, and Original Images may leave them resized",
        )
    });

    findings.push(if PROFILE_NEEDLES.iter().all(|needle| has(needle)) {
        Finding::new(
            "profiles",
            Verdict::Pass,
            "client fetches profiles from `users/<id>/profile` and reads their theme colours, effects and pronouns, which No Profile Themes and Fake Profile Themes rewrite and User Messages Pronouns reads",
        )
    } else {
        Finding::new(
            "profiles",
            Verdict::Warn,
            "client no longer mentions with_mutual_guilds, theme_colors, profile_effect and pronouns; profiles may load another way, and No Profile Themes, Fake Profile Themes and User Messages Pronouns may stop working",
        )
    });

    findings.push(if has(SPAMMER_NEEDLE) {
        Finding::new(
            "spammers",
            Verdict::Pass,
            "client hides likely spammers' messages, which iLoveSpam shows by clearing the spammer flag",
        )
    } else {
        Finding::new(
            "spammers",
            Verdict::Warn,
            "client no longer mentions JUMP_REJECTED_SPAM_TITLE; it may hide likely spammers another way, and iLoveSpam may stop working",
        )
    });

    findings.push(if has(SILENT_NEEDLE) {
        Finding::new(
            "silent",
            Verdict::Pass,
            "client knows the SUPPRESS_NOTIFICATIONS message flag, which Silent Messages sets on sends and One Ping Per DM on received DMs",
        )
    } else {
        Finding::new(
            "silent",
            Verdict::Warn,
            "client no longer mentions SUPPRESS_NOTIFICATIONS; Silent Messages and One Ping Per DM may stop silencing messages",
        )
    });

    findings.push(if SPOILER_NEEDLES.iter().all(|needle| has(needle)) {
        Finding::new(
            "spoilers",
            Verdict::Pass,
            "client knows the SPOILER_ file name prefix and the IS_SPOILER attachment flag, which Blur NSFW sets",
        )
    } else {
        Finding::new(
            "spoilers",
            Verdict::Warn,
            "client no longer mentions SPOILER_ or IS_SPOILER; Blur NSFW may stop hiding files",
        )
    });

    findings.push(if GREET_NEEDLES.iter().all(|needle| has(needle)) {
        Finding::new(
            "greet",
            Verdict::Pass,
            "client waves at new members through /greet with sticker_ids, which Greet Sticker Picker rewrites",
        )
    } else {
        Finding::new(
            "greet",
            Verdict::Warn,
            "client no longer mentions /greet or sticker_ids; Greet Sticker Picker may stop choosing the sticker",
        )
    });

    findings.push(if FILTER_NEEDLES.iter().all(|needle| has(needle)) {
        Finding::new(
            "message-filters",
            Verdict::Pass,
            "client knows the ignored relationship flag and the mute settings, which No Blocked Messages and Message Logger read",
        )
    } else {
        Finding::new(
            "message-filters",
            Verdict::Warn,
            "client no longer mentions user_ignored, user_guild_settings_version, channel_overrides or mute_config; ignored users may show and muted channels may be logged",
        )
    });

    findings.push(if STREAM_PREVIEW_NEEDLES.iter().all(|needle| has(needle)) {
        Finding::new(
            "screen-share",
            Verdict::Pass,
            "client uploads screen share thumbnails through /streams/<key>/preview, which No Screenshare Preview answers",
        )
    } else {
        Finding::new(
            "screen-share",
            Verdict::Warn,
            "client no longer mentions /streams/ or stream_preview_image; No Screenshare Preview may stop holding back thumbnails",
        )
    });

    findings.push(if AGE_GATE_NEEDLES.iter().all(|needle| has(needle)) {
        Finding::new(
            "age-gate",
            Verdict::Pass,
            "client reads nsfw_allowed and age_verification_status from the user, which NSFW Gate Bypass sets",
        )
    } else {
        Finding::new(
            "age-gate",
            Verdict::Warn,
            "client no longer mentions nsfw_allowed or age_verification_status; NSFW Gate Bypass may stop opening age-restricted channels",
        )
    });

    let builds_route = |route: &[u8]| {
        has(route)
            || immediate_pieces(route).is_some_and(|pieces| pieces.iter().all(|piece| has(piece)))
    };

    findings.push(if GIF_ROUTES.iter().all(|route| builds_route(route)) && GIF_NEEDLES.iter().all(|needle| has(needle)) {
        Finding::new(
            "gifs",
            Verdict::Pass,
            "client fills its GIF picker from /gifs/search, /gifs/suggest, /gifs/trending-gifs and /gifs/select, which GIF Provider Switcher answers",
        )
    } else {
        Finding::new(
            "gifs",
            Verdict::Warn,
            "client no longer mentions its /gifs routes or media_format; GIF Provider Switcher may stop filling the GIF picker",
        )
    });

    findings.push(if REPLY_NEEDLES.iter().all(|needle| has(needle)) {
        Finding::new(
            "replies",
            Verdict::Pass,
            "client shows a reply's referenced_message and says when it could not be loaded, which Valid Reply fills in",
        )
    } else {
        Finding::new(
            "replies",
            Verdict::Warn,
            "client no longer mentions REPLY_QUOTE_MESSAGE_NOT_LOADED or referenced_message; Valid Reply may stop helping",
        )
    });

    findings.push(if has(MENTION_NEEDLE) {
        Finding::new(
            "mentions",
            Verdict::Pass,
            "client shows mentions of users it does not hold as unknown-user, which Valid User fills in",
        )
    } else {
        Finding::new(
            "mentions",
            Verdict::Warn,
            "client no longer mentions UNKNOWN_USER_MENTION_PLACEHOLDER; Valid User may no longer be needed or may stop helping",
        )
    });

    findings.push(if BANNER_NEEDLES.iter().all(|needle| has(needle)) {
        Finding::new(
            "banners",
            Verdict::Pass,
            "client loads profile banners from the CDN's /banners/<id>/<hash>.png?size=, which USRBG answers",
        )
    } else {
        Finding::new(
            "banners",
            Verdict::Warn,
            "client no longer mentions /banners or .png?size=; USRBG may stop showing banners",
        )
    });

    findings.push(if AVATAR_NEEDLES.iter().all(|needle| has(needle)) {
        Finding::new(
            "avatars",
            Verdict::Pass,
            "client loads avatars from the CDN's /avatars/<id>/<hash>.png?size=, which UserPFP answers",
        )
    } else {
        Finding::new(
            "avatars",
            Verdict::Warn,
            "client no longer mentions /avatars/ or .png?size=; UserPFP may stop showing avatars",
        )
    });

    findings.push(if DECORATION_NEEDLES.iter().all(|needle| has(needle)) {
        Finding::new(
            "decorations",
            Verdict::Pass,
            "client reads avatar_decoration_data and loads /avatar-decoration-presets/, which Decor fills in and answers",
        )
    } else {
        Finding::new(
            "decorations",
            Verdict::Warn,
            "client no longer mentions avatar_decoration_data or /avatar-decoration-presets/; Decor may stop showing decorations",
        )
    });

    findings.push(if BADGE_NEEDLES.iter().all(|needle| has(needle)) {
        Finding::new(
            "badges",
            Verdict::Pass,
            "client loads profile badge icons from the CDN's /badge-icons/, which Global Badges answers",
        )
    } else {
        Finding::new(
            "badges",
            Verdict::Warn,
            "client no longer mentions /badge-icons/; Global Badges may stop showing badges",
        )
    });

    findings.push(if PLATFORM_NEEDLES.iter().all(|needle| has(needle)) {
        Finding::new(
            "platforms",
            Verdict::Pass,
            "client reads presences' client_status and the member list's updates, where Platform Indicators learns people's platforms",
        )
    } else {
        Finding::new(
            "platforms",
            Verdict::Warn,
            "client no longer mentions client_status or GUILD_MEMBER_LIST_UPDATE; Platform Indicators may stop knowing people's platforms",
        )
    });

    findings.push(if MESSAGE_LATENCY_NEEDLES.iter().all(|needle| has(needle)) {
        Finding::new(
            "message-latency",
            Verdict::Pass,
            "client carries MESSAGE_CREATE and message nonces, where Message Latency reads send and arrival delays",
        )
    } else {
        Finding::new(
            "message-latency",
            Verdict::Warn,
            "client no longer mentions MESSAGE_CREATE or nonce; Message Latency may stop measuring message delays",
        )
    });

    findings.push(if MEMBER_COUNTS_NEEDLES.iter().all(|needle| has(needle)) {
        Finding::new(
            "member-counts",
            Verdict::Pass,
            "client carries online_count, member_count, approximate counts and member list/join/leave events, where Member Counts learns server counts",
        )
    } else {
        Finding::new(
            "member-counts",
            Verdict::Warn,
            "client no longer mentions online_count, member_count, approximate counts or member list/join/leave events; Member Counts may stop showing server counts",
        )
    });

    findings.push(if CHANNEL_TYPING_NEEDLES.iter().all(|needle| has(needle)) {
        Finding::new(
            "channel-typing",
            Verdict::Pass,
            "client carries TYPING_START and USER_GUILD_SETTINGS_UPDATE, where Channel Typing learns active typers and mute changes",
        )
    } else {
        Finding::new(
            "channel-typing",
            Verdict::Warn,
            "client no longer mentions TYPING_START or USER_GUILD_SETTINGS_UPDATE; Channel Typing may stop showing typing marks or honouring mutes",
        )
    });

    findings.push(if ROLE_NEEDLES.iter().all(|needle| has(needle)) {
        Finding::new(
            "roles",
            Verdict::Pass,
            "client reads the user's own roles from merged_members and GUILD_MEMBER_UPDATE, where Relationship Notifier learns of a role taken away",
        )
    } else {
        Finding::new(
            "roles",
            Verdict::Warn,
            "client no longer mentions merged_members or GUILD_MEMBER_UPDATE; Relationship Notifier may stop telling of removed roles",
        )
    });

    findings.push(if WEB_SEARCH_NEEDLES.iter().all(|needle| has(needle)) {
        Finding::new(
            "web-search",
            Verdict::Pass,
            "client's Search with Google opens https://www.google.com/search?q=, which Replace Google Search rewrites",
        )
    } else {
        Finding::new(
            "web-search",
            Verdict::Warn,
            "client no longer builds https://www.google.com/search?q= for Search with Google; Replace Google Search may stop applying",
        )
    });

    #[cfg(unix)]
    findings.push(if HAND_OFF_NEEDLES.iter().all(|needle| has(needle)) {
        Finding::new(
            "hand-off",
            Verdict::Pass,
            "client takes later launches through its app.port listener, so a discord:// link opened while it runs through vibecord reaches it",
        )
    } else {
        Finding::new(
            "hand-off",
            Verdict::Warn,
            "client no longer mentions app.port and its `bad token` answer; a discord:// link opened while Discord runs through vibecord may be dropped",
        )
    });

    #[cfg(unix)]
    findings.push(if SELF_RESTART_NEEDLES.iter().all(|needle| has(needle)) {
        Finding::new(
            "self-restart",
            Verdict::Pass,
            "client restarts into its own updates through a helper vibecord follows",
        )
    } else {
        Finding::new(
            "self-restart",
            Verdict::Warn,
            "client no longer mentions --phoenix-linux-relaunch; after Discord updates itself it may run without vibecord until vibecord starts it again",
        )
    });

    let missing_quests: Vec<String> = QUEST_NEEDLES
        .iter()
        .filter(|needle| !has(needle))
        .map(|needle| String::from_utf8_lossy(needle).into_owned())
        .collect();

    findings.push(if missing_quests.is_empty() {
        Finding::new(
            "quests",
            Verdict::Pass,
            "client fetches quests from the routes and fields Hide Quests answers and Questify filters and auto-completes",
        )
    } else {
        Finding::new(
            "quests",
            Verdict::Warn,
            format!(
                "client no longer mentions {}; quests may come from elsewhere now, Hide Quests may let them show and Questify may stop filtering or auto-completing them",
                missing_quests.join(", ")
            ),
        )
    });

    findings.push(if known.is_empty() {
        Finding::new(
            "gateway",
            Verdict::Warn,
            "client mentions none of the configured gateway compressions; its gateway will be relayed without plugins until `surface.gateway_compressions` names the new one",
        )
    } else {
        Finding::new("gateway", Verdict::Pass, format!("client speaks {}", known.join(", ")))
    });
}

fn mod_fields(config: &Config) -> Vec<String> {
    let plugin = vibecord_plugins::HideClientMods::default();

    match (config.is_enabled(&plugin), config.settings_for(&plugin)) {
        (Ok(true), Ok(settings)) => vibecord_plugins::HideClientMods::fields_from(&settings),
        _ => Vec::new(),
    }
}

pub fn diagnose(paths: &Paths) -> Vec<Finding> {
    let mut findings = Vec::new();

    let config = match Config::load(&paths.config_file) {
        Ok(config) => {
            findings.push(Finding::new(
                "config",
                Verdict::Pass,
                format!("{} loads", paths.config_file.display()),
            ));
            config
        }

        Err(error) => {
            findings.push(Finding::new("config", Verdict::Fail, format!("{error}")));
            Config::default()
        }
    };

    let surface = match Surface::from_overrides(&config.surface) {
        Ok(surface) => {
            findings.push(Finding::new(
                "surface",
                Verdict::Pass,
                format!(
                    "intercepting {}",
                    surface.intercept_env().replace(',', ", ")
                ),
            ));
            surface
        }

        Err(error) => {
            findings.push(Finding::new("surface", Verdict::Fail, format!("{error}")));
            Surface::default()
        }
    };

    if let Err(error) = config.hosted_plugins(vibecord_plugins::builtin(&surface)) {
        findings.push(Finding::new("plugins", Verdict::Fail, format!("{error}")));
    }

    let missing = vibecord_proxy::missing_cpu_features();

    findings.push(if missing.is_empty() {
        Finding::new(
            "cpu",
            Verdict::Pass,
            "has every feature the TLS provider (graviola) needs",
        )
    } else {
        Finding::new(
            "cpu",
            Verdict::Fail,
            format!("lacks {missing:?}, which the TLS provider (graviola) needs"),
        )
    });

    #[cfg(unix)]
    findings.push(match trust::system_bundle() {
        Ok(path) => Finding::new("system-roots", Verdict::Pass, format!("{}", path.display())),
        Err(error) => Finding::new("system-roots", Verdict::Fail, format!("{error}")),
    });

    #[cfg(unix)]
    findings.push(shim_finding(&paths.shim));

    #[cfg(windows)]
    if config.inject.enabled {
        findings.push(match crate::launch::runtime_version() {
            Ok(version) => Finding::new(
                "panel",
                Verdict::Pass,
                format!("WebView2 {version} available for the in-client panel"),
            ),
            Err(error) => Finding::new(
                "panel",
                Verdict::Warn,
                format!(
                    "install the Microsoft Edge WebView2 Runtime for the in-client panel ({error})"
                ),
            ),
        });
    }

    #[cfg(windows)]
    if !paths.in_use() {
        findings.push(match crate::launch::trusted_roots() {
            Ok(roots) if roots.is_empty() => Finding::new(
                "user-roots",
                Verdict::Pass,
                "no vibecord certificate remains in the current user's trusted roots",
            ),
            Ok(roots) => Finding::new(
                "user-roots",
                Verdict::Warn,
                format!(
                    "vibecord is closed but certificates remain. Check these thumbprints in certmgr.msc before removing any leftover certificates ({})",
                    roots.join(", ")
                ),
            ),
            Err(error) => Finding::new(
                "user-roots",
                Verdict::Warn,
                format!("cannot inspect the current user's trusted roots: {error}"),
            ),
        });
    }

    let install = match phoenix::locate(&config.phoenix) {
        Ok(install) => {
            findings.push(Finding::new(
                "install",
                Verdict::Pass,
                format!(
                    "Phoenix {} at {}, launched through {}",
                    install.version_label(),
                    install.root.display(),
                    install.launcher.display()
                ),
            ));
            install
        }

        Err(error) => {
            findings.push(Finding::new("install", Verdict::Fail, format!("{error}")));
            return findings;
        }
    };

    match phoenix::running_processes(&install.root) {
        Ok(pids) if pids.is_empty() => {}

        #[cfg(unix)]
        Ok(pids) if launch::vibecord_is_serving(&paths.control_socket) => {
            findings.push(Finding::new(
                "running",
                Verdict::Pass,
                format!("Phoenix runs through vibecord (pid {pids:?})"),
            ))
        }

        Ok(pids) => findings.push(Finding::new(
            "running",
            Verdict::Warn,
            format!("Phoenix is already running (pid {pids:?}); close it before `vibecord run`"),
        )),
        Err(error) => findings.push(Finding::new(
            "running",
            Verdict::Warn,
            format!("cannot list processes: {error}"),
        )),
    }

    #[cfg(unix)]
    match install
        .client_binaries()
        .into_iter()
        .find(|path| is_elf(path))
    {
        Some(binary) => probe_binary(&binary, &surface, &mod_fields(&config), &mut findings),
        None => findings.push(Finding::new(
            "binary",
            Verdict::Fail,
            format!("no ELF client binary under {}/bin", install.root.display()),
        )),
    }

    #[cfg(windows)]
    {
        if is_windows_client(&install.launcher) {
            probe_binary(
                &install.launcher,
                &surface,
                &mod_fields(&config),
                &mut findings,
            );
        } else {
            findings.push(Finding::new(
                "binary",
                Verdict::Fail,
                format!("{} is not a Windows executable", install.launcher.display()),
            ));
        }

        findings.push(Finding::new(
            "features",
            Verdict::Pass,
            if config.inject.enabled {
                "native GPUI hooks are attempted before Phoenix starts. If their settings bundle cannot attach, Vibecord relaunches with the panel fallback"
            } else {
                "network plugins only. Set [inject] enabled = true to attempt native GPUI hooks"
            },
        ));
    }

    #[cfg(unix)]
    probe_inject(&config, &install, paths, &mut findings);
    #[cfg(unix)]
    findings.push(menu_entry_finding(paths));
    #[cfg(unix)]
    findings.push(autostart_finding(paths));

    findings
}

#[cfg(unix)]
fn other_discord_entries(entry: &Path) -> Vec<String> {
    let Some(directory) = entry.parent() else {
        return Vec::new();
    };
    let Ok(entries) = std::fs::read_dir(directory) else {
        return Vec::new();
    };

    entries
        .filter_map(Result::ok)
        .map(|found| found.path())
        .filter(|path| path != entry && path.extension().is_some_and(|ext| ext == "desktop"))
        .filter(|path| {
            std::fs::read_to_string(path).is_ok_and(|contents| autostart::starts_discord(&contents))
        })
        .filter_map(|path| Some(path.file_name()?.to_string_lossy().into_owned()))
        .collect()
}

#[cfg(unix)]
fn autostart_finding(paths: &Paths) -> Finding {
    let entry = &paths.autostart_entry;
    let shown = entry.display();
    let others = other_discord_entries(entry);

    if !others.is_empty() {
        return Finding::new(
            "autostart",
            Verdict::Warn,
            format!(
                "{} in {} start Discord at login, but vibecord only takes over {shown}, the name Phoenix 2.0.101321 writes",
                others.join(", "),
                entry.parent().unwrap_or(entry).display()
            ),
        );
    }

    let installed = install::installed_binary(paths).is_some();

    match (autostart::state(entry), installed) {
        (Ok(AutostartState::Missing), _) => Finding::new(
            "autostart",
            Verdict::Pass,
            "Discord is not set to start at login",
        ),
        (Ok(AutostartState::ThroughVibecord { .. }), true) => Finding::new(
            "autostart",
            Verdict::Pass,
            format!("{shown} starts Discord through vibecord at login"),
        ),
        (Ok(AutostartState::ThroughVibecord { .. }), false) => Finding::new(
            "autostart",
            Verdict::Warn,
            format!(
                "{shown} starts Discord through a vibecord copy that is gone; run `vibecord install` again"
            ),
        ),
        (Ok(AutostartState::Direct { .. }), true) => Finding::new(
            "autostart",
            Verdict::Warn,
            format!(
                "{shown} starts Discord without vibecord; the next launch through vibecord points it at vibecord"
            ),
        ),
        (Ok(AutostartState::Direct { .. }), false) => Finding::new(
            "autostart",
            Verdict::Pass,
            format!(
                "{shown} starts Discord without vibecord; `vibecord install` makes it start through vibecord"
            ),
        ),
        (Err(error), _) => Finding::new("autostart", Verdict::Warn, format!("{error}")),
    }
}

#[cfg(unix)]
fn menu_entry_finding(paths: &Paths) -> Finding {
    let entry = paths.desktop_entry.display();

    match install::state(paths) {
        Ok(EntryState::Managed {
            binary_present: true,
        }) => Finding::new(
            "menu-entry",
            Verdict::Pass,
            format!("{entry} starts Discord through vibecord"),
        ),
        Ok(EntryState::Managed {
            binary_present: false,
        }) => Finding::new(
            "menu-entry",
            Verdict::Fail,
            format!(
                "{entry} points at {}, which is gone; run `vibecord install` again",
                paths.install_directory.display()
            ),
        ),
        Ok(EntryState::Missing) => Finding::new(
            "menu-entry",
            Verdict::Pass,
            "not installed; `vibecord install` makes Discord's menu entry start it through vibecord",
        ),
        Ok(EntryState::Foreign) => Finding::new(
            "menu-entry",
            Verdict::Warn,
            format!(
                "{entry} was not written by vibecord, so `vibecord install` cannot take it over"
            ),
        ),
        Err(error) => Finding::new("menu-entry", Verdict::Warn, format!("{error}")),
    }
}

#[cfg(unix)]
fn probe_inject(config: &Config, install: &Install, paths: &Paths, findings: &mut Vec<Finding>) {
    if !config.inject.enabled {
        findings.push(Finding::new(
            "inject",
            Verdict::Pass,
            "in-client injection is off (`[inject] enabled = false`)",
        ));
        return;
    }

    let guard = CrashGuard::load(&paths.inject_crashes, &install.version_label());

    if guard.holds_hooks_back() {
        findings.push(Finding::new(
            "inject",
            Verdict::Warn,
            format!(
                "the hooks are held back, since Phoenix {} crashed right after starting with them {} times; `vibecord hooks --retry` uses them again",
                install.version_label(),
                guard.crashes()
            ),
        ));
    }

    let Some(client) = install.client_binary() else {
        return;
    };
    let reported = InjectReport::load(&paths.inject_status)
        .ok()
        .filter(|report| launch::reports_on(report, &client));

    let (report, seen) = match reported {
        Some(report) => (report, "installed at the last launch"),

        None => match vibecord_inject::check(&client) {
            Ok(report) => (report, "fit this build, which has not been launched yet"),

            Err(error) => {
                findings.push(Finding::new(
                    "inject",
                    Verdict::Warn,
                    format!("the hooks cannot be tried on the client: {error}"),
                ));
                return;
            }
        },
    };

    findings.push(Finding::new(
        "inject",
        Verdict::Pass,
        format!(
            "{} of {} hooks {seen} ({})",
            report.installed(),
            report.hooks.len(),
            report.image
        ),
    ));

    for hook in &report.hooks {
        if !hook.state.is_installed() {
            findings.push(Finding::new(
                "hook",
                Verdict::Warn,
                format!("{}: {}", hook.id, hook.detail),
            ));
        }

        for missing in &hook.missing {
            findings.push(Finding::new(
                "hook",
                Verdict::Warn,
                format!("{}: missing {missing}", hook.id),
            ));
        }
    }
}

#[cfg(unix)]
fn shim_finding(shim: &Path) -> Finding {
    let Ok(library) = std::fs::read(shim) else {
        return Finding::new(
            "shim",
            Verdict::Fail,
            format!(
                "{} is missing; build the whole workspace so it sits next to vibecord",
                shim.display()
            ),
        );
    };

    match launch::shim_fingerprint(&library) {
        Some(found) if found == FINGERPRINT_TAG => {
            Finding::new("shim", Verdict::Pass, format!("{}", shim.display()))
        }

        _ => Finding::new(
            "shim",
            Verdict::Fail,
            format!(
                "{} was built from other in-client code than this vibecord; build the whole workspace (`cargo build --workspace`)",
                shim.display()
            ),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scan_finds_needles_across_chunk_boundaries() {
        let path = std::env::temp_dir().join(format!("vibecord-scan-{}", std::process::id()));
        let mut contents = vec![b'x'; SCAN_CHUNK - 3];

        contents.extend_from_slice(b"getaddrinfo");
        contents.extend(vec![b'y'; 100]);
        std::fs::write(&path, &contents).unwrap();

        let found = scan(&path, &[b"getaddrinfo", b"SSL_CERT_FILE"]).unwrap();

        assert_eq!(found, vec![true, false]);

        std::fs::remove_file(&path).unwrap();
    }

    fn gifs_verdict(name: &str, pieces: &[&[u8]]) -> Verdict {
        let path = std::env::temp_dir().join(format!("vibecord-{name}-{}", std::process::id()));

        let contents: Vec<u8> = pieces.join(&b' ');

        std::fs::write(&path, &contents).unwrap();

        let mut findings = Vec::new();

        probe_binary(&path, &Surface::default(), &[], &mut findings);
        std::fs::remove_file(&path).unwrap();

        findings
            .into_iter()
            .find(|finding| finding.probe == "gifs")
            .unwrap()
            .verdict
    }

    #[test]
    fn short_routes_split_into_the_stores_that_build_them() {
        assert_eq!(
            immediate_pieces(b"/gifs/search"),
            Some(vec![b"/gifs/se".to_vec(), b"\x08arch".to_vec()])
        );
        assert_eq!(
            immediate_pieces(b"/gifs/suggest"),
            Some(vec![b"/gifs/su".to_vec(), b"/suggest".to_vec()])
        );
        assert_eq!(immediate_pieces(b"/gifs/s"), None);
        assert_eq!(
            immediate_pieces(b"/gifs/trending/x"),
            Some(vec![b"/gifs/tr".to_vec(), b"ending/x".to_vec()])
        );
        assert_eq!(immediate_pieces(b"/gifs/trending-gifs"), None);
    }

    #[test]
    fn gif_routes_built_from_immediates_still_pass() {
        let inline: [&[u8]; 7] = [
            b"/gifs/se",
            b"\x08arch",
            b"/gifs/su",
            b"/suggest",
            b"trending-gifs",
            b"/gifs/select",
            b"media_format",
        ];

        assert_eq!(gifs_verdict("gifs-inline", &inline), Verdict::Pass);
        assert_eq!(gifs_verdict("gifs-missing", &inline[2..]), Verdict::Warn);
    }

    #[test]
    fn a_client_with_every_needle_passes_every_binary_probe() {
        let path = std::env::temp_dir().join(format!("vibecord-needles-{}", std::process::id()));
        let surface = Surface::default();
        let mod_fields = vec!["has_client_mods".to_owned()];

        let mut contents: Vec<u8> = Vec::new();
        let groups = [
            APP_NEEDLES,
            UPLOAD_NEEDLES,
            QUEST_NEEDLES,
            IMAGE_NEEDLES,
            #[cfg(unix)]
            HAND_OFF_NEEDLES,
            #[cfg(unix)]
            SELF_RESTART_NEEDLES,
            PROFILE_NEEDLES,
            SPOILER_NEEDLES,
            GREET_NEEDLES,
            FILTER_NEEDLES,
            STREAM_PREVIEW_NEEDLES,
            AGE_GATE_NEEDLES,
            GIF_ROUTES,
            GIF_NEEDLES,
            REPLY_NEEDLES,
            BANNER_NEEDLES,
            AVATAR_NEEDLES,
            DECORATION_NEEDLES,
            BADGE_NEEDLES,
            WEB_SEARCH_NEEDLES,
            PLATFORM_NEEDLES,
            MESSAGE_LATENCY_NEEDLES,
            MEMBER_COUNTS_NEEDLES,
            CHANNEL_TYPING_NEEDLES,
            ROLE_NEEDLES,
            #[cfg(unix)]
            &[b"getaddrinfo", b"\0connect\0", b"SSL_CERT_FILE"],
            #[cfg(unix)]
            &[BIND_NEEDLE, b"discord-ipc-"],
            #[cfg(windows)]
            &[
                b"proxy-se",
                b"y-server",
                b"proxy settings",
                b"CertGetCertificateChain",
            ],
            &[ANSI_NEEDLE, SPAMMER_NEEDLE, SILENT_NEEDLE, MENTION_NEEDLE],
        ];

        for needle in groups.iter().flat_map(|group| group.iter()) {
            contents.extend_from_slice(needle);
            contents.push(b' ');
        }

        for name in surface.compressions.keys().chain(&mod_fields) {
            contents.extend_from_slice(name.as_bytes());
            contents.push(b' ');
        }

        std::fs::write(&path, &contents).unwrap();

        let mut findings = Vec::new();

        probe_binary(&path, &surface, &mod_fields, &mut findings);
        std::fs::remove_file(&path).unwrap();

        let failing: Vec<_> = findings
            .iter()
            .filter(|finding| finding.verdict != Verdict::Pass)
            .map(|finding| (finding.probe, &finding.detail))
            .collect();

        assert!(failing.is_empty(), "{failing:?}");
        assert!(findings.iter().any(|finding| finding.probe == "spammers"));
        assert!(findings.iter().any(|finding| finding.probe == "silent"));
        assert!(findings.iter().any(|finding| finding.probe == "spoilers"));
        assert!(findings.iter().any(|finding| finding.probe == "greet"));
        assert!(
            findings
                .iter()
                .any(|finding| finding.probe == "message-filters")
        );
        assert!(
            findings
                .iter()
                .any(|finding| finding.probe == "screen-share")
        );
        assert!(findings.iter().any(|finding| finding.probe == "age-gate"));
        assert!(findings.iter().any(|finding| finding.probe == "gifs"));
        assert!(findings.iter().any(|finding| finding.probe == "replies"));
        assert!(findings.iter().any(|finding| finding.probe == "mentions"));
        assert!(findings.iter().any(|finding| finding.probe == "banners"));
        assert!(findings.iter().any(|finding| finding.probe == "avatars"));
        assert!(
            findings
                .iter()
                .any(|finding| finding.probe == "decorations")
        );
        assert!(findings.iter().any(|finding| finding.probe == "badges"));
        assert!(findings.iter().any(|finding| finding.probe == "web-search"));
        assert!(findings.iter().any(|finding| finding.probe == "platforms"));
        assert!(
            findings
                .iter()
                .any(|finding| finding.probe == "message-latency")
        );
        assert!(
            findings
                .iter()
                .any(|finding| finding.probe == "member-counts")
        );
        assert!(
            findings
                .iter()
                .any(|finding| finding.probe == "channel-typing")
        );
        assert!(findings.iter().any(|finding| finding.probe == "roles"));
        #[cfg(unix)]
        assert!(findings.iter().any(|finding| finding.probe == "local-rpc"));
    }
}
