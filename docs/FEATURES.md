# Features

## In-client integration

- [M] **Redraw the vibecord page after a change.** The page (`hooks/settings_view.rs`,
  `.claude/rules/inject.md`) saves a toggle at once, but GPUI redraws only notified views and
  vibecord has no way to notify one yet, so the switch shows its new state only on the next
  repaint (moving the pointer off it usually triggers one). Find a callable redraw: an
  out-of-line `Window::refresh` or `App::refresh_windows`, or a Phoenix function that only
  notifies the `UserSettings` view, found from a string anchor; failing that, read the
  `UserSettings` entity id from the builder's `Context` and copy the inlined notify path.
  **Done when** clicking a switch on the vibecord page flips it at once, with the pointer left
  where it is.
- [L] **Plugin settings on the vibecord page.** The page lists every plugin with a native
  switch row; its settings are still edited on the `/vibecord` panel. Add a native row per
  setting from `PluginView::settings` (`kind` gives `bool`, `integer { min, max }`, `text`,
  `choice { options }`): a switch row for `bool` the way plugins get one today, and a select
  and a text field built from Phoenix's own GPUI functions, found with `vibecord-xref` from a
  settings page that draws each one, with their change handlers swapped for vibecord's the way
  `on_click`'s slot is. A change goes through
  `Request::SetValue`. A faulted plugin should say so on its row. **Done when** every setting
  of every plugin can be changed on the vibecord page, the change lands in `config.toml`, takes
  effect in the running session, and shows after a relaunch.
- [M] **Top-level entries in the message context menu.** Plugins' message commands reach Phoenix
  only under **Apps ▸** today. Put them at the top level of the message menu (anchor
  `discord-desktop-chat/src/chat/context_menu.rs`) the way the settings row was added: borrow an
  existing item or provider rather than extend an enum, and prefer string anchors over byte
  patterns. **Done when** each running plugin's message commands appear at the top level of the
  menu and run, and `vibecord hooks` shows the hook on.
- [L] **GPUI theming and message decorations.** The vibecord page shows a hook can run inside
  a render path and build native elements (`hooks/settings_view.rs`). Draw decorations the wire
  cannot express (MessageLogger's red is an `ansi` code block today, so deleted text loses its
  formatting) and read Discord's design tokens, confirming each struct layout live before
  relying on it and keeping layouts out of fixed offsets (`.claude/rules/inject.md`). **Done when** a deleted message keeps its markdown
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
