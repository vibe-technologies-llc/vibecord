# Features

## In-client integration

- [L] **First concrete in-client hooks.** `hooks::builtin()` in `vibecord-inject` holds only the
  `mutex-probe` diagnostic. vibecord's settings panel and its message context-menu entries now
  ride the network layer (`/vibecord` and **Apps ▸**, `.claude/rules/app.md`); what still needs
  code inside Phoenix is placement Discord's own UI does not offer an application: a top-level
  vibecord entry in the settings sidebar (anchor `discord-desktop/src/nav/settings/user/footer.rs`)
  that opens the same panel, and entries at the top level of the message menu (anchor
  `discord-desktop-chat/src/chat/context_menu.rs`). Author them with the `phoenix-hook-dev`
  skill against Phoenix's own GPUI render and menu functions located by pattern, since FreeType
  and libc pthread symbols are off the hot path (`.claude/rules/inject.md`); a hot hook uses
  `InlineHook::install_with`. **Done when** both hooks resolve uniquely and install on the
  current Phoenix (`vibecord hooks` shows them on), their detours run while the UI is used, and
  `mutex-probe` is gone from `builtin()`.
- [L: blocked First concrete in-client hooks] **GPUI theming and message decorations.** Once a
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
