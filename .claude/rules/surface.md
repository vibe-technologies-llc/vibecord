---
paths:
  - crates/vibecord-surface/**
  - crates/vibecord/src/phoenix.rs
  - crates/vibecord/src/handoff.rs
  - crates/vibecord/src/doctor.rs
---

# The Phoenix surface

`Surface` (`crates/vibecord-surface/src/surface.rs`) is the single description of what vibecord assumes about Phoenix:
which hosts to intercept, which of them are gateways or crash-report sinks, the gateway query parameter names, the
encodings the bridge understands (`bridged_encoding` for JSON, `etf_encoding`), the compression it asks upstream for (`gateway_query.upstream_compression`), the transport compression names it can re-frame, the CDN and media-proxy hosts
plugins write links to (`media_hosts`), and Discord's web host with the release-channel and legacy
aliases its links may carry (`link_hosts`: `canonical`, `aliases`), and what the client's local RPC server binds
(`local_rpc`: the `discord-ipc-` socket prefix and TCP ports 6463 to 6472, which No RPC has the shim refuse). Its defaults are built from `DEFAULT_*` constants;
`SurfaceOverrides` (the `[surface]` config section) replaces or extends each one. Gateway and crash-report hosts are always
added to the intercept list; `crash_report_hosts = []` stops intercepting Sentry. `voice_hosts` (`*.discord.media`)
are never intercepted; the Windows proxy tunnels them on any port (`windows.md`). Plugins receive the `Surface` through
`vibecord_plugins::builtin(&surface)`.

`HostPattern` accepts an exact host, `*.domain` (any depth of subdomain) or one `*` inside the first label
(`gateway-*.discord.gg`). Wildcards need at least two labels after them, so a pattern can never cover a whole TLD.
`Surface::certificate_domains` reduces the patterns to the minimal set of domains used as the authority's
name constraints.

## Observed in Phoenix 2.0.101321 (client `0.1.0`, December 2026)

- Production builds ignore the `LIBDISCORD_API_BASE` / `LIBDISCORD_GATEWAY_URL` / `LIBDISCORD_ENV` environment knobs
  (the binary says they need the `dev` feature), so redirecting at the network layer is the only route.
- The binary imports `getaddrinfo` and `connect` from glibc, has no own DNS resolver, and is not setuid: preloading
  works. HTTP goes through reqwest/hyper with rustls and `rustls-platform-verifier`, which honours `SSL_CERT_FILE`.
- The gateway URL is `wss://gateway.discord.gg/?encoding=json&v=<n>&compress=zstd-stream`. The client decodes zstd
  with ruzstd and falls back to `zlib-stream` if zstd fails. Resume URLs use `gateway-<region>.discord.gg`.
- Through vibecord the client logs in, takes READY through the bridge and decodes the raw-block `zstd-stream` it
  writes (first live run, December 2026). Its gateway upgrade sends `Origin: https://discord.com` and a Chrome/Electron
  `User-Agent`; Cloudflare refuses the same request with a lowercase `origin` (`proxy-rest.md`).
- REST at startup is all `GET` plus `POST /api/v9/science` (JSON), which No Track answers locally. The
  `clips/autoclips/game-capabilities` calls return `401` with or without vibecord.
- API host `discord.com`, gateway `gateway.discord.gg`, QR login `remote-auth-gateway.discord.gg` (deliberately not
  bridged), crash reports to `*.ingest.us.sentry.io`.
- The startup log (`~/.config/discord/phoenix/logs/libdiscord.log`, `"message":"endpoints"`) prints the hosts it uses.
  Super properties (`X-Super-Properties` header, base64 JSON, and the IDENTIFY `properties`) carry
  `has_client_mods`; analytics events carry `uses_client_mods`. Hide Client Mods forces both to `false` and the
  `mod-flag` doctor probe warns if the client stops mentioning them.
- Typing `/` in the composer fetches `GET /api/v9/users/@me/application-command-index`
  (`applications`, `application_commands`, `version`) and lists user-installed apps' commands
  with Discord's own picker. The message context menu has an **Apps ▸** submenu for type-3
  commands. The binary handles `INTERACTION_CREATE`/`SUCCESS`/`FAILURE`/`MODAL_CREATE`, and its
  theme carries `ansi-*` colours for `ansi` code blocks. The vibecord application builds on all of
  this (`app.md`); the `app` and `ansi` doctor probes watch it.
- Files are sent through Discord's upload-URL flow: `POST channels/{id}/attachments` with
  `files[{id, filename, file_size, is_clip}]` answers `attachments[{id, upload_url,
  upload_filename}]`, the bytes go straight to `upload_url` (cloud storage, not intercepted), and
  the message send is JSON whose `attachments[]` carry `filename` and `uploaded_filename`. Read
  from the binary (`upload_url`, `uploaded_filename`, `get_upload_url_time_ms`,
  `num_upload_attempts`; its one `multipart/form-data` builder sits with the feedback-report
  `files[`/`logs[` parts). Seen on the wire (2.0.101321, December 2026): two files pasted into
  the message box went out as one `POST channels/{id}/attachments` each **the moment they were
  attached**, long before the send, which was one JSON `POST channels/{id}/messages`; Discord
  showed each file under the `filename` of that send. The `upload` doctor
  probe watches it.
  File Upload assumes, none of it seen yet, that Phoenix accepts an `upload_url` on its API host,
  trusts the proxy's certificate for that `PUT`, sends each file whole (no `Content-Range`), takes a
  bare `200` as done, and accepts the `id` echoed as it was sent. Whether it refuses a file over the
  account's limit before asking for a URL is unknown.
- Attachment and embed images load from the media proxy (`media.discordapp.net`) with
  `width=`, `&height=` and `format=webp` appended (read from the binary next to
  `crates/channels/src/new_message.rs`, not yet seen on the wire); avatars, emojis and stickers
  use `?size=` on the CDN instead. Original Images relies on it (the `images` doctor probe).
- IDENTIFY sends `capabilities` 1767421 (`PRIORITIZED_READY_PAYLOAD`, bit 5, among them) and a
  `client_state` with `api_code_version` and per-guild `guild_versions` from its local cache.
  READY then lists every guild (each with `joined_at`, `data_mode` and `version`; those sent
  `partial` carry no `properties`, so no name) and all relationships, but only part of
  `private_channels`: one channel on an account with 192 relationships (seen live, December
  2026). Nothing may read READY's `private_channels` as the full list of DMs. The whole
  `client_state` is `api_code_version`, `guild_versions`, `highest_last_message_id`,
  `private_channels_version`, `read_state_version`, `user_guild_settings_version` and
  `user_settings_version`; a `partial` guild has no `channels`, only `channel_updates` (`{id,
  last_message_id}` of channels changed since its version) and `partial_updates`. With the four
  cache versions emptied (Read All) every guild comes `full` with its channels, `read_state` is
  `partial: false`, and Phoenix boots on it normally.
- READY lists the account's linked accounts in `connected_accounts`, each with its `type`
  (`github`, `spotify`, `playstation`, `xbox`), seen live on 2.0.101652 (December 2026). Questify's
  console check reads it.
- The voice state survives a resume: with the gateway stalled for 100 seconds mid-call (the proxy
  paused), Phoenix reconnected, got RESUMED on the same session and at once sent an op 4 with the
  channel it was in, while voice went on (2.0.101652, December 2026).
- Read states: the binary has `/read-states/ack-bulk` (`libdiscord/crates/http/src/routes/read_states.rs`)
  and handles `MESSAGE_ACK` and `CHANNEL_UNREAD_UPDATE`, but also keeps read states in its local
  store (`read_state_version`, `read_state_resync_version`), so READY's `read_state` may be
  partial: seen live with `partial: true`, one entry of type 2 (`badge_count`, `last_acked_id`).
  Type 0 entries carry `last_message_id`, `mention_count`, `flags` and `last_pin_timestamp`.
  Read All's body (`read_states[{channel_id, message_id, read_state_type}]`) is accepted with
  `204`, and Discord echoes a `MESSAGE_ACK` per channel to the session, which Phoenix applies.
- Quests (read from the binary's `libdiscord/crates/http/src/routes/quests.rs` strings):
  `GET /quests/@me` (`quests`, `excluded_quests`, `quest_enrollment_blocked_until`,
  `quest_access_suspended_until`), `GET /quests/@me/claimed`, `/quests/get-decisions`
  (`decisions`, `batch_ttl_seconds`, with `num_decisions_requested`, `visible_guild_ids`,
  `client_ad_session_id` named next to it), `/quests/decision`, `/quests/preview`, and per-quest `/quests/{id}/enroll`, `/video-progress`, `/console/stop`,
  `/claim-reward`; gateway `QUESTS_USER_STATUS_UPDATE`, `QUESTS_USER_COMPLETION_UPDATE`,
  `QUEST_PREVIEW_UPDATE`. Hide Quests answers all of them; the `quests` doctor probe watches them.
  Questify's reading of `GET /quests/@me` held against the real answer (2.0.101321, December 2026):
  with `hidden_terms = "Warframe"` the Warframe quest left the Quests home and every other stayed,
  the page asking `quests/@me` again each time it opens.
  Seen on the wire with Hide Quests off (December 2026): `GET /quests/earned-decision` and `GET
  /quests/get-decisions` at startup (a `GET`, not the `POST` the strings suggested, so Hide Quests
  answers both methods), `GET /quests/decision`, and `GET /quests/@me` with
  `users/@me/achievements/unread-state` and `users/@me/virtual-currency/balance` when the Quests
  home opens. With Hide Quests on (2.0.101321, December 2026), the startup `GET /quests/@me` and
  `GET /quests/get-decisions` were answered locally (`200`), nothing for `/quests` reached
  Discord, the client logged no warning after them, and the account panel showed no promo.
  Turned on mid-run (December 2026), it answered the Quests home's `GET /quests/@me` and the
  Claimed tab's `GET /quests/@me/claimed` locally: the home read "there are no Quests for you
  right now", the Claimed tab its empty state, and a server's member list showed no promo. The
  orb balance in the Quests header (`users/@me/virtual-currency/balance`) still shows; it is a
  count, not a promo.
  Questify's auto-completion reads these request shapes from the binary's route strings and
  Equicord's native helper, not yet seen on the wire: `POST /quests/{id}/enroll` with
  `location: 11` (the `QUEST_HOME_DESKTOP` content value) and a quest's `metadata_sealed` and
  `traffic_metadata_sealed` when present; `POST /quests/{id}/video-progress` with
  `{timestamp, stack_trace}` (its `stack_trace` is the client's call stack, which Equicord
  blanks); `POST /quests/{id}/heartbeat` with `{application_id, terminal, stack_trace}` and
  optionally `stream_key`, `executable_path` and `executable_fingerprint` (the binary names
  `HeartbeatBody` with those fields). An `ACHIEVEMENT_IN_ACTIVITY` quest goes through
  `GET /oauth2/tokens` (`[{id, application: {id}}]`) and
  `POST /oauth2/authorize?client_id=…&response_type=code&scope=identify%20applications.entitlements&state=`
  with `{authorize: true}` answering `{location: "…?code=…"}`,
  `POST /applications/{id}/proxy-tickets` with `{}` answering `{ticket}`, then over the web at
  `https://{app}.discordsays.com/.proxy/acf/authorize` (headers `X-Auth-Token:`, empty for
  authorize, `X-Discord-Quest-ID`, and a `Referer` carrying `discord_proxy_ticket`) with `{code}`
  answering `{token}`, `…/.proxy/acf/quest/progress` with `X-Auth-Token: <token>` and
  `{progress, quest_id}` answering `{status: "ok"}`, and `DELETE /oauth2/tokens/{grant}` when the
  grant did not exist before.
- Profiles come from `GET users/{id}/profile` (`with_mutual_guilds`, `with_mutual_friends`), whose
  `user_profile` and `guild_member_profile` carry `theme_colors` and `profile_effect` (read from
  the binary's profile customisation strings, not yet seen on the wire). No Profile Themes
  and Fake Profile Themes rely on it (the `profiles` doctor probe).
- Likely spammers: the binary's user-flag names run in bit order with `SPAMMER` right after
  `BOT_HTTP_INTERACTIONS` (bit 19), so bit 20 as on the web, and it carries the "likely a
  spammer" notices (`JUMP_REJECTED_SPAM_TITLE`). iLoveSpam relies on it (the `spammers` probe).
- Phoenix has its own Spotify integration (`api.spotify.com`) and names the activity fields
  `sync_id`, `album_id` and `artist_ids`, which Spotify Share Commands reads from the presence it
  sends; not yet seen on the wire.
- Age gate: the user object's field list carries `nsfw_allowed` and `age_verification_status`
  beside the `AGE_GATE_NSFW_*` screens, as on the web, where 3 means a verified adult; not yet
  seen on the wire. NSFW Gate Bypass sets both (the `age-gate` doctor probe).
- GIF picker: `libdiscord/crates/http/src/routes/gifs.rs` builds `/gifs/search`,
  `/gifs/suggest`, `/gifs/trending`, `/gifs/trending-gifs` and `/gifs/select` with
  `media_format` (the binary also names `tinywebp`, which Linux clients ask for on the web), and
  its strings call the picker's provider Klipy (`static.klipy.com`); not yet seen on the wire.
  GIF Provider Switcher answers them (the `gifs` doctor probe). In 2.0.101652 the routes are the
  same, but `/gifs/search`, `/gifs/suggest` and `/gifs/trending` are no longer strings: the code
  writes them with `movabs` immediates into the path buffer (`/gifs/se` then `arch` at offset 8;
  `/suggest` at 5 then `/gifs/su`; `trending` at 6 then `/gifs/tr`), while `/gifs/select` and
  `/gifs/trending-gifs` stay in the route table's string run with `media_format`.
- Profile banners load from the CDN as `banners/<user>/<hash>.png?size=` (the strings sit
  beside `avatars/` and `.png?size=`), as on the web; not yet seen on the wire. USRBG answers
  them (the `banners` doctor probe).
- The binary also holds `/avatars/`, `/avatar-decoration-presets/`, `/badge-icons/` and
  `avatar_decoration_data`, the routes and field UserPFP, Decor and Global Badges rely on, as on
  the web; not yet seen on the wire (the `avatars`, `decorations` and `badges` doctor probes).
- The message menu's **Search with Google** (`SEARCH_WITH_GOOGLE`) opens
  `https://www.google.com/search?q=` followed by the encoded text, through the same opener as a
  clicked link, so `on_open_link` sees it (the `web-search` doctor probe).
- Screen shares: the binary builds `/streams/<stream key>/preview` beside
  `voice/stream_preview_image.rs` (and `/preview?version=` to fetch others'), the web client's
  thumbnail upload route; not yet seen on the wire. No Screenshare Preview answers the `POST`
  (the `screen-share` doctor probe).
- Single instance: a running Phoenix writes `~/.config/discord/phoenix/app.port` (`<port> <32 hex
  token>\n`, mode 0600; the `phoenix/` directory sits beside the `phoenix-<version>` installs) and
  listens on `127.0.0.1:<port>`. A later launch sends `<token>\n<JSON array of its arguments>\n`
  and the running one answers `ok\n` and acts on them (a `discord://` link navigates; seen with
  `strace` on a plain second Phoenix, December 2026), or another line such as `bad token`.
  `handoff.rs` speaks it for `vibecord run` (`launch.md`); the `hand-off` doctor probe watches
  `app.port` and `bad token`.
- The start-at-login switch writes `~/.config/autostart/discord.desktop` pointing at the
  distribution's launcher and rewrites it at every launch while on (`launch.md`); the
  `autostart` doctor probe watches the file name.
- Install layout: `phoenix-<version>/{Discord, discord-packaging.json, bin/discord-phoenix, lib/discord-phoenix/}`.
  `discord-packaging.json` names the launcher in `runtime_executable`; `phoenix.rs` prefers it and falls back to
  `Discord` then `bin/discord-phoenix`. The newest version directory wins, compared numerically.
- Updates: `https://updates.discord.com/distributions/phoenix/manifests/latest?channel=<stable|ptb|canary>&platform=linux&arch=x64`
  names the newest build, and `https://<channel>.dl2.discordapp.net/distro/phoenix/<channel>/linux/x64/<version>/full.distro`
  is it whole (a brotli tar), which `fetch-client.sh` in the `phoenix-update` skill reads. Phoenix updates itself
  from the same feed (`launch.md`).
- REST can be refused wholesale while the gateway works: on 2.0.101652 (December 2026, the staff
  account; again on 2.0.101989 and 2.0.102170) Discord answered every REST request, `GET channels/<c>/messages` included, with `403
  {"message": "internal network error", "code": 40333}`, and a plain Phoenix launched without
  vibecord got the same, so it was not the proxy. On 2.0.102170 the cause was the user's VPN: once
  they had fixed it, the next launch had no `403` and channels loaded. Phoenix then shows **Messages Failed To Load**
  with **Try Again** and draws channels from its local cache, and every plugin that learns from
  REST responses (Who Reacted's reactors, the GIF picker's front page) has nothing to work with.
  The same on 2.0.102204, again gone once the user had fixed the VPN.
  Before blaming a hook for missing data, check the run log for `403` answers, and ask about a VPN.
- Phoenix does not save an attachment itself: **Download**, the button on a file's card,
  opens the attachment's `cdn` address with `xdg-open`
  (seen on 2.0.102204, December 2026; a click on the name asks `POST attachments/refresh-urls` first).
  A file vibecord made up on an intercepted host can therefore not be downloaded, since the browser
  asks Discord. Small text files are drawn in
  the message with their contents, a full view and a wrap switch.

- Local RPC (2.0.102204): the client imports `bind` from libc and holds "every discord-ipc slot and RPC port is
  taken; this account has no local RPC", so it copes with every `bind` being refused; not yet seen with the shim
  refusing them. The socket prefix and port range are the ones Discord's RPC clients look for (the `local-rpc`
  doctor probe).

## Changing assumptions

A new fact about Phoenix goes into the surface defaults (or `phoenix.rs`) and gets a probe in `doctor.rs`, so the next
update that breaks it is reported by `vibecord doctor` instead of surfacing as a silent failure.
