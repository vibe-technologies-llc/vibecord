---
paths:
  - crates/vibecord-proxy/src/app/**
  - crates/vibecord-proxy/src/exchange.rs
  - crates/vibecord-proxy/src/gateway.rs
  - crates/vibecord/src/settings_file.rs
---

# The vibecord application

vibecord's settings UI and its context-menu entries are a **virtual user-installed Discord
application** that exists only inside the proxy (`crates/vibecord-proxy/src/app/`). Phoenix draws
it with its own slash-command picker, ephemeral messages, buttons, selects and modals, so it
looks native, needs nothing inside the binary and survives updates the same way the rest of the
network layer does. The in-client hook route (`docs/FEATURES.md`) is only for things this cannot
reach, such as a top-level entry in the settings sidebar.

## Identity

`APPLICATION_ID` is a fixed synthetic snowflake (minted for 2026-12-11), its bot user has the same
id, `/vibecord` is `APPLICATION_ID + 1`, and message commands follow from `+ 2` in `builtin()`
order across every plugin, whether on or off, so ids stay stable while plugins are toggled.
Every command is `integration_types: [1]` (user install) and `contexts: [0, 1, 2]`.

## Listing (`App::extend_index`)

Phoenix fetches `GET /users/@me/application-command-index` when the composer opens the command
picker (observed live, December 2026). The exchange buffers that response and appends the
application and its commands: `/vibecord` with a `plugin` choice per plugin, plus one type-3
command per `MessageCommand` of each running plugin. These show under **Apps ▸** in the message
context menu. Upstream's `version` is kept.

## Answering (`App::recognise`, `App::respond`)

`POST /interactions` is always buffered. A payload (JSON, or the `payload_json` part of a
multipart body) whose `application_id` is ours never leaves the machine: the exchange answers
`204` and, after a short delay so the HTTP reply lands first, publishes the gateway events the
real service would send on the `App` feed (`tokio::sync::broadcast`). Anything else is forwarded
byte for byte, and plugins' request hooks do not see interactions.

| Interaction | Events pushed to the client |
|---|---|
| `/vibecord` (type 2, command type 1) | `INTERACTION_CREATE`, `INTERACTION_SUCCESS`, `MESSAGE_CREATE` (type 20, ephemeral) |
| Apps ▸ command (type 2, command type 3) | the same with message type 23, then any `CommandReply::dispatches` |
| Button or select (type 3) | `INTERACTION_CREATE`, `INTERACTION_SUCCESS`, `MESSAGE_UPDATE` of the panel |
| **Edit values** button | `INTERACTION_CREATE`, `INTERACTION_MODAL_CREATE` |
| Modal submit (type 5) | `INTERACTION_CREATE`, `INTERACTION_SUCCESS`, `MESSAGE_UPDATE` of the panel named in the modal's `custom_id` |

A message command needs the target message, which the client does not send (only `target_id`).
The exchange fetches `GET <api>/channels/<channel>/messages?around=<id>&limit=3` with the
client's own headers (after the header hooks) and passes the match, or `None` for a deleted
message, as `MessageInvocation::message`.

Every bridge subscribes to the feed and writes injected dispatches through its encoder with
`s` set to the highest sequence the host has seen (`PluginHost::last_sequence`), so a resume
after an injection never skips a real event. With no gateway open the reply is dropped with a
warning.

## The panel (`panel.rs`)

Rendering is pure: `overview` and `plugin` build the content and at most five action rows; a
`custom_id` is `vibecord:<verb>[:plugin[:key]]` and `Action::parse` reads it back, so the panel
keeps no state of its own. Bools are toggle buttons, choices are selects, integers and text go
through the **Edit values** modal. What does not fit in five rows is named as config-only.

## Saving

Changes go through `App::set_enabled` / `App::set_value`, which the control socket shares
(`control.md`): `PluginHost::set_enabled` / `update_setting` (validated, then the plugin is
`configure`d again) and then the `SettingsStore` the CLI passes to `Proxy::bind`:
`ConfigFileSettings` edits `config.toml` with `toml_edit`, so comments and layout survive, writes
through a sibling file and a rename, adds `version` to a new file and refuses a file at another
config version rather than mix shapes (`config.md`). A failed save keeps the change for the
session and says so on the panel. Tests use `SessionOnlySettings`.

A plugin turned on mid-session only sees traffic from then on; anything it rewrites at login
(READY spoofs) needs a Discord restart, which the panel says.
