---
paths:
  - crates/vibecord-control/**
  - crates/vibecord-proxy/src/control.rs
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
`set_inject { enabled }`, `query { plugin, question }`, `act { plugin, action }`. `Response` is tagged by
`result`:

- `plugins { plugins }` answers `list`: every plugin in `builtin()` order as a `PluginView` (id,
  name, description, `enabled`, `required`, `faulted`, and each setting's key, description, `kind` and current
  JSON `value`). `kind` mirrors `SettingKind`: `bool`, `integer { min, max, default }`,
  `text { default }` (a missing `default` reads as empty), `choice { options }`, so a page can draw a switch, a number row with a reset, a text
  field or a select.
- `changed { plugin, saved }` answers a change with the plugin's new state. `saved` is
  `to_config`, or `session_only { detail }` when the store refused: the change holds for the
  session, as on the panel.
- `link { url }` answers `open_link` with the link to open: what the plugins made of it
  (`PluginHost::open_link`), or the same link when none changed it.
- `about { about }` answers `about` with an `AboutView`: vibecord's version, whether
  `[inject] enabled` is set for the next launch, and the paths of `config.toml` and the data
  directory, which the in-client page shows and opens.
- `injected { about, saved }` answers `set_inject`: the change is saved as `[inject] enabled`
  and applies at the next launch; `about.inject` changes only when the save succeeded.
- `answer { answer }` answers `query` with the named plugin's `on_query` (`PluginHost::query`),
  `null` when the plugin is off, faulted or has no answer; an unknown plugin is refused. In-client
  code reads plugin state this way (Call Timer's `call`). It also answers `act` with the
  plugin's `on_action` (`PluginHost::act`), which may queue effects such as background fetches
  (Read All's `read_all`, from the rail button); `null` the same way.
- `refused { refusal }`: `unknown_plugin`, `required_plugin { plugin }` (turning off a
  plugin that is always on), `invalid_value { plugin, key, detail }` (the
  `SettingsError` text), `malformed_request`, `request_too_long` (lines are capped at `MAX_LINE`,
  64 KiB, and the connection closes after an over-long one).

The wire types are the contract between two binaries built from the same tree (the CLI and the
shim, kept in step by the fingerprint check), so the protocol has no version field. `Client` is
blocking (`std::os::unix::net`) with a caller-chosen timeout, since its user runs inside Phoenix
with no async runtime; `Client::from_env` reads `VIBECORD_CONTROL_SOCKET`.

## Server (`vibecord-proxy/src/control.rs`)

`Proxy::bind_control(path, about)` takes the launch's `About` and creates the parent directory `0700`, removes a stale socket left by
a crashed run (but refuses to delete anything that is not a socket), binds, and sets the socket
`0600`. `ControlServer::run` serves each connection on its own task. `answer` maps a change onto
`App::set_enabled` / `App::set_value` / `App::set_inject`, the same path the `/vibecord` panel takes, so changes are
validated, `configure`d and saved to `config.toml` through the one `SettingsStore`;
`open_link` onto `PluginHost::open_link`, `query` onto `PluginHost::query` and `act` onto `PluginHost::act`.

`tests/control.rs` drives a real proxy through `Client`: listing, changes and their saves,
refusals, a failing store, `about` and the in-client switch, link rewriting, a malformed line, the socket's mode, and
stale-socket replacement.
