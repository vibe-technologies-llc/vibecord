# Features

## In-client integration

- [L] **vibecord's own settings page.** The sidebar row is live (`settings-title`,
  `settings-sidebar-entry`, `.claude/rules/inject.md`) and opens the borrowed page (Phoenix Dev, or
  Party Mode on staff accounts), whose body is still empty. The data side is built: the control
  socket (`vibecord-control`, `.claude/rules/control.md`) lists every plugin with its settings and
  applies changes through the same path as the `/vibecord` panel, and Phoenix receives its path in
  `VIBECORD_CONTROL_SOCKET`. Left: fill the page through the provider call the `settings-body-*`
  hooks already redirect, returning vibecord's builder there instead of `(0, 0)`, and have the
  builder produce a view listing every plugin from `Client::plugins` with its on/off switch and
  its settings as native rows (switches, selects, text fields), built from Phoenix's own GPUI
  functions found with `vibecord-xref` (the Developer arm of the same dispatcher builds a native
  switch row to copy); a row's change goes back through `Client::send`. **Done when** clicking
  vibecord in Phoenix's settings shows every plugin and its settings, a change there lands in
  `config.toml` and takes effect in the running session, and the page survives a relaunch.
- [M] **Top-level entries in the message context menu.** Plugins' message commands reach Phoenix
  only under **Apps ▸** today. Put them at the top level of the message menu (anchor
  `discord-desktop-chat/src/chat/context_menu.rs`) the way the settings row was added: borrow an
  existing item or provider rather than extend an enum, and prefer string anchors over byte
  patterns. **Done when** each running plugin's message commands appear at the top level of the
  menu and run, and `vibecord hooks` shows the hook on.
- [L: blocked vibecord's own settings page] **GPUI theming and message decorations.** Once a
  hook runs inside a render path, draw decorations the wire cannot express (MessageLogger's red
  is an `ansi` code block today, so deleted text loses its formatting) and read Discord's design
  tokens, confirming each struct layout live before relying on it and keeping layouts out of
  fixed offsets (`.claude/rules/inject.md`). **Done when** a deleted message keeps its markdown
  and is tinted with Discord's danger colour by an in-client hook.

## Platforms

- [L] **Windows.** The shim is Linux-only. Windows needs DLL-proxy injection hooking `ws2_32`'s
  resolver and `connect`, plus a way to make the client trust the per-launch authority. **Done
  when** `vibecord run` on Windows reaches the proxy with plugins active and `vibecord doctor` has
  Windows probes for each new assumption.
- [L: blocked decision] **macOS.** `DYLD_INSERT_LIBRARIES` is blocked by the hardened runtime
  unless Discord is re-signed ad hoc, which breaks its own updater and code-signature checks. The
  user decides whether re-signing is acceptable or macOS waits for another route. **Done when**
  the ruling is recorded and, if accepted, `vibecord run` on macOS reaches the proxy with plugins
  active.

## Gateway

- [M] **ETF gateway encoding.** A gateway asked for with `encoding=etf` is relayed without
  plugins. Phoenix uses JSON today; if the doctor's `gateway` probe or the startup log ever shows
  ETF, decode it to the same `Dispatch`/`GatewayCommand` events in the bridge and encode back.
  **Done when** an ETF gateway in `tests/end_to_end.rs` runs plugins the same as JSON.
