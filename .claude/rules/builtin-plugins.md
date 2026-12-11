---
paths:
  - crates/vibecord-plugins/src/**
---

# The built-in plugins

`builtin()` order is the order they run in (`plugin-host.md`). How each one works, and what it
depends on in Discord's wire format:

| Plugin (id) | Default | Hooks | Mechanism |
|---|---|---|---|
| No Track (`no-track`) | on | `on_request` | Answers `routes::is_telemetry` (`science`/`metrics`/`track`) with 204, and uploads to the surface's crash-report hosts with `200 {}` when `block_crash_reports`, so nothing leaves the machine |
| Hide Quests (`hide-quests`) | off | `on_request`, dispatches | Answers every `/quests…` API call locally: `@me` and `@me/claimed` with empty `quests`, `get-decisions` (`GET` or `POST`) with no `decisions` and a one-hour `batch_ttl_seconds`, anything else with Discord's `404` body; drops the quest gateway events (`surface.md`) |
| Hide Client Mods (`hide-client-mods`) | on | headers, IDENTIFY, analytics bodies | Forces every field named in `fields` to `false`, recursively, in the base64 `X-Super-Properties` header, IDENTIFY `properties` and analytics events. The `mod-flag` doctor probe watches the same names |
| Silent Typing (`silent-typing`) | off | `on_request` | Answers `POST channels/*/typing` locally with 204 |
| Message Logger (`message-logger`) | on | dispatches, Apps ▸ Edit History / Remove Deleted, `/message-log`, saved state | Remembers up to `cache_size` recent messages from `MESSAGE_CREATE`, merging each `MESSAGE_UPDATE`'s fields into what it remembered so a partial update keeps the author and attachments. Every deletion or edit it records also goes into a log of the last `log_size` (500; 0 turns it off) entries (author, text, earlier versions, attachment names, deletion time), saved as `version` 1 and restored at launch; `/message-log` lists the current channel's entries. On `MESSAGE_UPDATE` keeps the old text with the time it was replaced and puts each earlier version above the current text as a faint subtext line, after Vencord's look (`-# [<edited_prefix>] old <edited_suffix>`, the suffix `(edited)` and the prefix empty by default, no emoji and no time; times stay in **Edit History** and `/message-log`). The user's own messages (logged only with `ignore_self` off) keep their text as sent, because Phoenix fills the edit box from the text it holds and the history would land in it. Replaces `MESSAGE_DELETE` (and the known ids of `MESSAGE_DELETE_BULK`) with a `MESSAGE_UPDATE` tombstone: the earlier versions, then with `deleted_style = "faint"` (the default) the text as faint subtext lines like an earlier version, the last ending in ` (deleted)` (left off when `deleted_marker` is set), with `"red"` the whole text as an `ansi` code block coloured red (`(deleted)` when it had none; mentions resolved to names, custom emoji to `:name:`, fences broken with a zero-width space), with `"subtext"` the text as written and `-# (deleted)`; a non-empty `deleted_marker` (empty by default) replaces that note with `-# <deleted_marker> · <t:…:R>`. A kept deletion stays remembered, later updates to it are dropped, and **Remove Deleted** forgets it and sends the client a real `MESSAGE_DELETE`. Older configs that put `-# ` into `deleted_marker`/`edited_prefix` are read without it |
| No Blocked Messages (`no-blocked-messages`) | off | dispatches | Drops `MESSAGE_CREATE`/`MESSAGE_UPDATE` whose author is in `Session::blocked_users` |
| No Reply Mention (`no-reply-mention`) | off | `on_request` | On a message send with a `message_reference`, sets `allowed_mentions.replied_user = false`, adding an `allowed_mentions` that parses users, roles and everyone when the client sent none |
| Clear URLs (`clear-urls`) | on | `on_request` | Strips tracking parameters from links in sent and edited message content |
| Fake Nitro (`fake-nitro`) | off | READY/USER_UPDATE, sends and edits | Replaces emojis and stickers the real account cannot use (decided from `Session`) with links on the surface's `media_hosts` (`cdn` for emojis, `media_proxy` for stickers); with `spoof_premium` sets `premium_type` to Nitro in what the client sees so it offers the pickers |
| Anonymise File Names (`anonymise-file-names`) | off | `on_request` | Renames `files[].filename` on `POST channels/*/attachments` (the upload-URL request, so the name never reaches Discord) and remembers the last 64 names it issued; on the message send that follows, gives each attachment the issued name its `uploaded_filename` ends in, or a fresh one. Keeps the extension and a `SPOILER_` prefix |
| Platform Spoof (`platform-spoof`) | off | IDENTIFY | Rewrites `properties.browser` and `os` to the chosen platform's values |
| Experiments (`experiments`) | off | READY/USER_UPDATE | Sets the staff bit in the user's `flags` in what the client sees |
| View Raw (`view-raw`) | on | Apps ▸ View Raw / View JSON | Answers with the target message's markdown source in a code block, or its JSON as Discord returns it |
| Read All (`read-all`) | off | dispatches, `/read-all`, Discord fetches | Learns each channel's last message from READY guilds (channels and threads), private channels, `GUILD_CREATE`, `CHANNEL_CREATE`/`THREAD_CREATE`, `MESSAGE_CREATE` and `CHANNEL_UNREAD_UPDATE`, and how far it is read from READY `read_state.entries` (type 0 only), `MESSAGE_ACK` and the user's own messages. `/read-all` posts `read-states/ack-bulk` with `{channel_id, message_id, read_state_type: 0}` per unread channel, 100 per request: a guild channel only when its read state is known and behind, a private one also without one. Answers how many Discord accepted |
| Relationship Notifier (`relationship-notifier`) | off | dispatches, `DELETE` requests, effects | Keeps each account's friends, pending requests, guilds and group DMs from READY (relationships by `user` or the READY `users` list, guild names from `name` or `properties.name`) and the live events, and saves them per user id (`version` 1). Notifies when `RELATIONSHIP_REMOVE` drops a friend or a request, `GUILD_DELETE` without `unavailable` drops a guild, or a group DM is deleted or `CHANNEL_RECIPIENT_REMOVE` names the user, unless the user's own `DELETE` on that relationship, guild or channel went through the proxy first. At READY, compares with the saved snapshot and reports what went while Discord was closed (at most ten notices, then a count), skipping a list READY did not carry and guilds when READY lists none |
| Original Images (`original-images`) | off | `intercept_hosts`, `on_request_target` | Has the surface's `media_proxy` host intercepted at launch, then on `GET` `/attachments/`, `/ephemeral-attachments/` and `/external/` requests that carry `width` or `height` removes both and adds `quality=lossless` unless a quality is set, so the image comes at its original size as lossless webp. Every image then passes the proxy; the `images` doctor probe watches the parameters |
| Media Links (`media-links`) | on | Apps ▸ Media, web fetches | Lists the message's attachment links (`[name](<url>)`, size, and length for voice messages, flagged `1 << 13`) under **Attachments** or **Voice message**, and stickers on the surface's `cdn` host (`.png`, `.gif` for format 4, `.json` for Lottie). Fetches up to three text attachments of at most 64 KiB (a `text/*` or listed JSON/YAML/XML type, or a known source extension) from the CDN, which needs no session, and shows the first 1200 characters of each in a code block |
| Translate (`translate`) | off | Apps ▸ Translate, a web fetch | Sends the message text to `service_url` (Google Translate's `translate_a/single`, `client=gtx&sl=auto&dt=t`) for `target_language`, and answers with the joined segments plus a subtext naming the detected language and the service. The only built-in that sends message text off the machine, so it is off by default and its description names the host |
| Open In App (`open-in-app`) | off | `on_open_link` | Rewrites a link Phoenix opens, per service setting: `open.spotify.com/[intl-xx/]<kind>/<id>` to `spotify:<kind>:<id>`, Steam store, help and community links to `steam://openurl/<link>`, `store.epicgames.com/<path>` to `com.epicgames.launcher://store/<path>`, `[listen.]tidal.com/[browse/]<kind>/<id>` to `tidal://<kind>/<id>`, and `music.apple.com` album, artist, playlist, song and curator links to `itunes://music.apple.com/<path>`. Query and fragment are dropped except for Steam, which gets the whole link. Only exact hosts match, and a link with userinfo or a port stays as it is. Needs the `open-link` hook (`inject.md`) |
| Unit Converter (`unit-converter`) | on | Apps ▸ Convert Units | Scans the message text for lengths, masses, volumes (US measures) and temperatures, merges feet followed by inches (`5'11"`, `6 ft 2 in`), and answers one line per quantity not already in `system` (`metric` or `imperial`), in the unit that fits its size. Single-letter units (`m`, `g`, `l`, `C`, `F`) match only in their own case, quote marks only directly after the number, and a number glued to a letter or inside `<t:…>` markup is skipped |

## Conventions

- An account spoof (premium, staff) only rewrites what the client receives; decisions about what the account can really do
  read `HookContext::session`, which the host fills from the unmodified events (Fake Nitro's
  premium check relies on this).
- Plugins that edit message bodies share `routes::is_message_send`/`is_message_edit`; READY and
  USER_UPDATE user objects go through `routes::user_object`, and No Track and Hide Client Mods share
  `routes::is_telemetry`. A new shared route goes in
  `routes.rs`, not into a second plugin's constants.
- Markdown helpers shared by plugins (code blocks with broken fences, subtext lines, readable
  mentions) live in `markdown.rs`.
- Body rewrites see only JSON requests. Phoenix sends messages with files as JSON after
  uploading them through upload URLs (`surface.md`); the `upload` doctor probe warns if it stops,
  since multipart sends would then skip every message plugin.

## Not carried over from Equicord

- ShowHiddenChannels: Discord fixed it server-side, so hidden channels cannot be shown any more.
- SpotifyCrack: the user ruled it out.
