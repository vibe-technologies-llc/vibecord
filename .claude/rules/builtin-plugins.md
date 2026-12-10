---
paths:
  - crates/vibecord-plugins/src/**
---

# The built-in plugins

`builtin()` order is the order they run in (`plugin-host.md`). How each one works, and what it
depends on in Discord's wire format:

| Plugin (id) | Default | Hooks | Mechanism |
|---|---|---|---|
| NoTrack (`no-track`) | on | `on_request` | Answers `routes::is_telemetry` (`science`/`metrics`/`track`) with 204, and uploads to the surface's crash-report hosts with `200 {}` when `block_crash_reports`, so nothing leaves the machine |
| HideClientMods (`hide-client-mods`) | on | headers, IDENTIFY, analytics bodies | Forces every field named in `fields` to `false`, recursively, in the base64 `X-Super-Properties` header, IDENTIFY `properties` and analytics events. The `mod-flag` doctor probe watches the same names |
| SilentTyping (`silent-typing`) | off | `on_request` | Answers `POST channels/*/typing` locally with 204 |
| MessageLogger (`message-logger`) | on | dispatches | Remembers up to `cache_size` recent messages from `MESSAGE_CREATE`; on `MESSAGE_UPDATE` keeps the old text and appends it as `edited_prefix` lines; replaces `MESSAGE_DELETE` (and the known ids of `MESSAGE_DELETE_BULK`) with a `MESSAGE_UPDATE` tombstone carrying the history and `deleted_marker` |
| NoBlockedMessages (`no-blocked-messages`) | off | dispatches | Drops `MESSAGE_CREATE`/`MESSAGE_UPDATE` whose author is in `Session::blocked_users` |
| NoReplyMention (`no-reply-mention`) | off | `on_request` | On a message send with a `message_reference`, sets `allowed_mentions.replied_user = false`, adding an `allowed_mentions` that parses users, roles and everyone when the client sent none |
| ClearURLs (`clear-urls`) | on | `on_request` | Strips tracking parameters from links in sent and edited message content |
| FakeNitro (`fake-nitro`) | off | READY/USER_UPDATE, sends and edits | Replaces emojis and stickers the real account cannot use (decided from `Session`) with links on the surface's `media_hosts` (`cdn` for emojis, `media_proxy` for stickers); with `spoof_premium` sets `premium_type` to Nitro in what the client sees so it offers the pickers |
| AnonymiseFileNames (`anonymise-file-names`) | off | `on_request` | Renames `attachments[].filename` on message sends, keeping the extension and a `SPOILER_` prefix |
| PlatformSpoof (`platform-spoof`) | off | IDENTIFY | Rewrites `properties.browser` and `os` to the chosen platform's values |
| Experiments (`experiments`) | off | READY/USER_UPDATE | Sets the staff bit in the user's `flags` in what the client sees |

## Conventions

- An account spoof (premium, staff) only rewrites what the client receives; decisions about what the account can really do
  read `HookContext::session`, which the host fills from the unmodified events (FakeNitro's
  premium check relies on this).
- Plugins that edit message bodies share `routes::is_message_send`/`is_message_edit`; READY and
  USER_UPDATE user objects go through `routes::user_object`, and NoTrack and HideClientMods share
  `routes::is_telemetry`. A new shared route goes in
  `routes.rs`, not into a second plugin's constants.
- Body rewrites see only JSON message requests today, so messages sent as multipart are missed
  (`docs/BUGS.md`).
