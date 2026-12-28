---
paths:
  - crates/vibecord-control/**
  - crates/vibecord-proxy/src/control.rs
  - crates/vibecord-proxy/src/control/**
  - crates/vibecord-proxy/tests/control.rs
---

# The control socket

In-client code (the vibecord settings page inside Phoenix) needs the plugin list and a way to
change it. It reaches the plugin host over a Unix socket the proxy serves, not over the
intercepted TLS port: the socket is local by construction, needs no certificate, and its file
permissions keep other users out.

## Protocol (`vibecord-control`)

One JSON object per line each way, one response per request, requests answered in order on a
connection that stays open. `Request` is tagged by `op`: `list`, `set_enabled { plugin,
enabled }`, `set_value { plugin, key, value }`, `open_link { url }`, `about`,
`set_inject { enabled }`, `set_automatic_updates { enabled }`, `update`, `query { plugin, question }`, `act { plugin, action }`,
`menu_entries { message }`, `run_message_command { plugin, command, guild, channel, message }`,
`control { plugin, control, input }` (`input` any JSON, `null` when left out).
`Response` is tagged by `result`:

- `plugins { plugins }` answers `list`: every plugin in `builtin()` order as a `PluginView` (id,
  name, description, `enabled`, `required`, `faulted`, `fault { hook, message, can_restart }` when
  faulted, and each setting's key, description, `kind`, current
  JSON `value` and `shown`). `kind` mirrors `SettingKind`, each with its `default`: `bool { default }`,
  `integer { min, max, default }`, `text { default }`, `choice { default, options }` and
  `list { default, options }` (a JSON array value), options being `{value, label}`; a missing `default`
  reads as empty or false. `shown` (true when left out) is false while one of the setting's `requires`
  conditions fails: the page leaves the row out, and `plugin_switches` reads such a `bool` as off, as the
  plugin does, and such a text as missing. A `set_value` whose `configure` panics is refused as `plugin_off`
  (`ControlError::FaultedOnSetting`) and the old value is kept. `set_enabled` with `true` on a
  faulted plugin starts it again (`plugin-host.md`), writing no config when it was already enabled,
  and is refused as `plugin_off` when it cannot.
- `changed { plugin, saved }` answers a change with the plugin's new state. `saved` is
  `to_config`, or `session_only { detail }` when the store refused: the change holds for the
  session, as on the panel.
- `link { url }` answers `open_link` with the link to open: what the plugins made of it
  (`PluginHost::open_link`), or the same link when none changed it.
- `about { about }` answers `about` with an `AboutView`: vibecord's version, whether
  `[inject] enabled` is set for the next launch, and the paths of `config.toml` and the data
  directory, which the in-client page shows and opens. `update` holds the updater's `automatic` switch
  and `stage` (`update.md`), and is missing when this copy does not update itself. `sync` is the last finished sync and last
  failure (`sync.md`), missing when settings sync is not signed in; the page puts it in its status
  line. `update` (check, or
  build what was found) answers with it at once, without waiting for the work.
- `updates_set { about, saved }` answers `set_automatic_updates`, saved as `[update] automatic`.
- `injected { about, saved }` answers `set_inject`: the change is saved as `[inject] enabled`
  and applies at the next launch; `about.inject` changes only when the save succeeded.
- `answer { answer }` answers `query`, `act` and `control` with what the named plugin's
  `on_control` says (`PluginHost::query`, `act`, `control`). For `query` and `act` the answer is
  `null` when the plugin is off, faulted or does not know the name; an unknown plugin is refused.
  In-client code reads plugin state with `query` (Call Timer's `call`) and triggers work with
  `act` (Read All's `read_all`, from the rail button). `control` carries an input for any
  in-client control of a plugin's own (Anonymise File Names' `file` switch beside each file in
  the message box, `Client::control`); a plugin that is off or faulted is refused, not `null`.
- `entries { entries }` answers `menu_entries` with the `MenuEntry { plugin, command, icon }`s (`icon` is `edit`, `delete`, `translate` or `hide`, left out when none, so a peer without it still parses) the
  running plugins offer for that message at the top level of its menu
  (`PluginHost::menu_entries`), in plugin order.
- `started` answers `run_message_command` once the command is checked and its run spawned.
- `refused { refusal }`: `unknown_plugin`, `required_plugin { plugin }` (turning off a
  plugin that is always on), `invalid_value { plugin, key, detail }` (the
  `SettingsError` text), `plugin_off { plugin }` and `unknown_command { plugin, command }`
  (running a command of a plugin that is off or faulted, or one it does not declare; also a
  `control` for a plugin that is off), `unknown_control { plugin, control }` and
  `invalid_control_input { plugin, control }` (the plugin's `ControlRefusal`),
  `malformed_request`, `request_too_long` (requests are capped at `MAX_LINE`,
  64 KiB, and the connection closes after an over-long one). Responses have their own cap,
  `MAX_RESPONSE` (4 MiB), checked by the client: `plugins` with every built-in passed 64 KiB in
  December 2026.

`known` holds the plugin ids, setting keys and request names that code on both sides of the
socket spells: the plugins' `META`s, the in-client hooks and the Windows panel. It
lists only those, not every plugin's (`plugins.md`). Config migrations spell their ids themselves,
since they must keep writing what they wrote when a plugin is renamed.

The wire types are the contract between two binaries built from the same tree (the CLI and the
shim, kept in step by the fingerprint check), so the protocol has no version field. `Client` is
blocking (`std::os::unix::net`) with a caller-chosen timeout, since its user runs inside Phoenix
with no async runtime; `Client::from_env` reads `VIBECORD_CONTROL_SOCKET`. A client that returned an error
must be dropped: replies carry no id, so a late one would answer the next request. The hooks share one
through their worker (`inject.md`), which sets the timeout per request (`set_timeout`).

## Server (`vibecord-proxy/src/control.rs`, `control/unix.rs`)

`Control` answers a `Request` in process, on every platform: the Windows panel holds one directly
(`Proxy::control`, `windows.md`). The socket below is the Unix transport in front of it.

`Proxy::bind_control(path, about, updates)` takes the launch's `About` (with its `SyncReport`, `NoSync` in tests) and its `Updates` (`NoUpdates` when
there is no updater) and creates the parent directory `0700`, removes a stale socket left by
a crashed run (but refuses to delete anything that is not a socket), binds, and sets the socket
`0600`. `ControlServer::run` serves each connection on its own task. `answer` maps a change onto
`App::set_enabled` / `App::set_value` / `App::set_inject` /
`App::set_automatic_updates`, the same path the `/vibecord` panel takes, so changes are
validated, `configure`d and saved to `config.toml` through the one `SettingsStore`;
`open_link` onto `PluginHost::open_link`, `query` onto `PluginHost::query`, `act` onto `PluginHost::act` and
`control` onto `PluginHost::control`.

`run_message_command` runs a message command the way **Apps ▸** does, without an interaction
from the client: when the plugin wants the target (`wants_command_target`, `app.md`) it fetches it with `GET channels/<channel>/messages?around=<id>&limit=3`
using the latest session's headers (`Shared::latest_session`; with none it warns and stops),
builds an `Interaction::MessageCommand` with no nonce, hands it to `App::respond` and delivers the
answer through the exchange's `deliver`, at once (only an interaction waits for its HTTP reply
to land first), so fetches and later rounds behave as for an
interaction. Seen live (December 2026): Message Logger's **Edit History** run this way showed
"<user> used Edit History" and the ephemeral answer in the channel, with `guild` left empty.

`tests/control.rs` drives a real proxy through `Client`: listing, changes and their saves,
refusals, a failing store, `about` and the in-client switch, link rewriting, menu entries and
refused menu runs, in-client controls (Anonymise File Names' `file` and its refusals), a malformed line, the socket's mode, and stale-socket replacement.
