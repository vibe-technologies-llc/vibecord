---
paths:
  - crates/vibecord/src/doctor.rs
---

# `vibecord doctor`

Every compatibility assumption vibecord makes about Phoenix has a probe here, so an update that
breaks one is named instead of surfacing as a silent failure. `doctor` never launches or touches
the running client; it reads the config, the install, the client binary, vibecord's own
menu entry and Discord's start-at-login entry on disk.

Each probe yields a `Finding` with a `Verdict`: `Pass`, `Warn` (vibecord still runs but something
degrades, such as a gateway relayed without plugins) or `Fail` (a launch cannot work). Any `Fail`
makes the command exit non-zero. A probe that cannot read what it checks never passes.

| Probe | Checks |
|---|---|
| `config`, `plugins`, `surface` | The config parses, every plugin accepts its settings, the `[surface]` overrides are valid |
| `cpu` | The CPU has the features graviola, the rustls provider, needs (`missing_cpu_features`; `vibecord run` refuses with `UnsupportedCpu` too) |
| `system-roots`, `shim` | A system CA bundle exists to build the trust bundle on; the shim is where `paths.rs` expects it and carries this CLI's in-client fingerprint |
| `install`, `running` | A Phoenix install is found; it is not already running outside vibecord (warn; a client whose control socket answers passes) |
| `binary` | An ELF client binary exists under the install's `bin/` and can be read |
| `preload` | The client is not setuid/setgid, so the loader honours `LD_PRELOAD` |
| `dns` | It imports `getaddrinfo` and `connect` from libc; warns if it also carries `hickory-proto` |
| `trust` | It mentions `SSL_CERT_FILE`, so the per-launch bundle is read |
| `local-rpc` | It imports `bind` from libc and holds the surface's `local_rpc.socket_prefix` (`discord-ipc-`), so the shim can refuse its local RPC server for No RPC; warns otherwise |
| `mod-flag` | It still names the fields Hide Client Mods scrubs (taken from that plugin's configured `fields`) |
| `gateway` | It mentions at least one of the surface's gateway compressions |
| `app` | It mentions `/application-command-index`, `INTERACTION_SUCCESS` and `INTERACTION_MODAL_CREATE`, which the vibecord application relies on (`app.md`); warns otherwise |
| `upload` | It mentions `upload_url` and `uploaded_filename`, so messages with files are sent as JSON after an upload-URL request; warns that multipart sends would skip plugins otherwise |
| `images` | It mentions `&height=` and `format=webp`, the resize parameters Original Images removes from media-proxy requests; warns that images may stay resized otherwise |
| `quests` | It mentions `/quests/@me`, `/quests/get-decisions`, `excluded_quests` and `batch_ttl_seconds`, the routes and response fields Hide Quests answers, and `quest_name`, `rewards_config`, `task_config_v2`, `join_operator` and `claimed_at`, the quest fields Questify filters by, plus `video-progress`, `heartbeat`, `proxy-tickets`, `oauth2/tokens`, `oauth2/authorize`, `discordsays.com`, `traffic_metadata_sealed`, `stack_trace`, `/users/@me/connections`, `connected_accounts` and `USER_CONNECTIONS_UPDATE`, the routes and fields Questify's auto-completion uses; warns that quests may show, go unfiltered or stop completing otherwise |
| `profiles` | It mentions `with_mutual_guilds`, `theme_colors`, `profile_effect` and `pronouns`, the profile route's query, the fields No Profile Themes clears and Fake Profile Themes fills, and the one User Messages Pronouns reads; warns that they may stop working otherwise |
| `spammers` | It mentions `JUMP_REJECTED_SPAM_TITLE`, its likely-spammer warning, so it hides messages by the user flag iLoveSpam clears; warns otherwise |
| `spoilers` | It mentions the `SPOILER_` file name prefix and the `IS_SPOILER` attachment flag, which Blur NSFW sets on received files; warns otherwise |
| `greet` | It mentions `/greet` and `sticker_ids`, the route and field of the wave at new members that Greet Sticker Picker rewrites; warns otherwise |
| `message-filters` | It mentions `user_ignored`, the relationship flag No Blocked Messages reads for ignored users, and `user_guild_settings_version`, `channel_overrides` and `mute_config`, the mute settings Message Logger's `ignore_muted` reads; warns otherwise |
| `screen-share` | It mentions `/streams/` and `stream_preview_image`, the route a screen share's thumbnail is uploaded to, which No Screenshare Preview answers; warns otherwise |
| `age-gate` | It mentions `nsfw_allowed` and `age_verification_status`, the user fields that gate age-restricted channels and NSFW Gate Bypass sets; warns otherwise |
| `gifs` | It mentions `/gifs/search`, `/gifs/suggest`, `trending-gifs`, `/gifs/select` and `media_format`, the GIF picker's routes GIF Provider Switcher answers; warns otherwise. A route of 12 to 16 bytes also counts when the client builds it in code from immediates (`immediate_pieces`: its first 8 bytes, then `08` and its last 4 for 12 bytes, or its last 8 for 13 to 16), as 2.0.101652 does for `/gifs/search` and `/gifs/suggest` |
| `replies` | It mentions `REPLY_QUOTE_MESSAGE_NOT_LOADED` and `referenced_message`, the reply state Valid Reply fills in; warns otherwise |
| `mentions` | It mentions `UNKNOWN_USER_MENTION_PLACEHOLDER`, the `unknown-user` mention Valid User fills in; warns otherwise |
| `banners` | It mentions `/banners` and `.png?size=`, the CDN route of profile banners USRBG answers; warns otherwise |
| `avatars` | It mentions `/avatars/` and `.png?size=`, the CDN route of avatars UserPFP answers; warns otherwise |
| `decorations` | It mentions `avatar_decoration_data` and `/avatar-decoration-presets/`, which Decor fills in and answers; warns otherwise |
| `badges` | It mentions `/badge-icons/`, the CDN route of profile badge icons Global Badges answers; warns otherwise |
| `platforms` | It mentions `client_status` and `GUILD_MEMBER_LIST_UPDATE`, the presence field and member list event Platform Indicators reads people's platforms from; warns otherwise |
| `message-latency` | It mentions `MESSAGE_CREATE` and `nonce`, the dispatch and field Message Latency reads send and arrival delays from; warns otherwise |
| `member-counts` | It mentions `online_count`, `member_count`, `approximate_member_count`, `approximate_presence_count`, `GUILD_MEMBER_LIST_UPDATE`, `GUILD_MEMBER_ADD` and `GUILD_MEMBER_REMOVE`, the fields and events Member Counts reads server counts from; warns otherwise |
| `channel-typing` | It mentions `TYPING_START` and `USER_GUILD_SETTINGS_UPDATE`, the gateway events Channel Typing reads typing state and channel mutes from; warns otherwise |
| `roles` | It mentions `merged_members` and `GUILD_MEMBER_UPDATE`, where Relationship Notifier's `role_removals` reads the user's own roles; warns otherwise |
| `web-search` | It holds `SEARCH_WITH_GOOGLE` and `https://www.google.com/search?q=`, the link the message menu's Search with Google opens and Replace Google Search rewrites; warns otherwise |
| `silent` | It mentions `SUPPRESS_NOTIFICATIONS`, the message flag (`1 << 12`) Silent Messages sets on sends and One Ping Per DM on received DMs; warns that both may stop silencing otherwise |
| `hand-off` | It mentions `app.port` and `bad token`, the single-instance listener a later `vibecord run` hands its `discord://` link to (`launch.md`); warns that such links may be dropped otherwise |
| `ansi` | It carries the `ansi-red` theme colour that draws Message Logger's red deletions; warns with the `deleted_style = "subtext"` fix otherwise |
| `menu-entry` | The `discord.desktop` that `vibecord install` writes: passes when absent or when it points at an installed copy that exists, fails when that copy is gone, warns when a file vibecord did not write holds the name |
| `autostart` | Phoenix's start-at-login entry (`launch.md`): passes when absent, when it starts the installed vibecord, or when vibecord is not installed; warns when it starts Discord without an installed vibecord (until the next launch), when it points at a vibecord copy that is gone, or when another `.desktop` in the autostart directory starts a `discord` program |
| `self-restart` | It mentions `--phoenix-linux-relaunch`, the helper it restarts into its own updates with, which vibecord follows (`launch.md`); warns otherwise |
| `inject`, `hook` | With `[inject]` on: the last launch's status report when it is about the installed client, otherwise every hook tried on the client file (`vibecord_inject::check`); one warning per hook that did not install and per part one is missing, and a warning while the crash guard holds the hooks back |

On Windows `system-roots`, `shim`, `preload`, `dns`, `local-rpc`, `hand-off`, `self-restart`, `inject`, `hook`,
`menu-entry` and `autostart` do not apply. `binary` checks for a PE executable, `trust` for
`CertGetCertificateChain`, and these are added:

| Probe | Checks |
|---|---|
| `proxy` | The client mentions `proxy-server` (whole, or in the two pieces the compiler splits it into) and `proxy settings`, so `--proxy-server` reaches the proxy; warns otherwise |
| `panel` | With `[inject]` on: the WebView2 runtime is installed; warns otherwise |
| `user-roots` | While vibecord is closed, no vibecord certificate is left in the user's trusted roots; warns with the thumbprints otherwise |
| `features` | Says whether the panel is on and what stays Linux only |

Binary probes stream the file in chunks and look for byte needles, carrying the overlap so a needle
split across a chunk boundary is still found (`scan_finds_needles_across_chunk_boundaries`). A needle
is looked up only among the ones handed to `scan`, so each new constant joins that list;
`a_client_with_every_needle_passes_every_binary_probe` fails when one does not.

A new assumption gets a new probe in the same change. Its detail line says what broke and, where
the user can fix it without a rebuild, which config key does it.
