# Architecture debt

Code that works but repeats itself or tangles concerns, found by the December 2026 audit of the
plugin and hook layers. Each entry is a refactor with no change in behaviour unless it says so.

## In-client hooks

Each step ends with every hook installing under the gdb harness (`inject.md`) on the installed
Phoenix with the same `inject-status.json`, and a live launch in the test server drawing the
settings page, platform icons and reaction avatars.

- [M] **One control-socket worker for hooks.** Sixteen hooks each refresh their answer over the
  control socket with their own thread, client and freshness rules (the message menu waits up to
  150 ms on render). Direction: one worker with one kept `Client`, a `Feed<T>` (question,
  freshness, non-blocking `latest()`, redraw on change) and `fire()` for one-shot actions;
  `is_switched_on` honours `SettingView::shown`. **Done when** the hooks read feeds and no
  render waits on the socket.
- [M] **Split the settings view.** `hooks/settings_view.rs` (about 2500 lines) mixes locating,
  page building, translation helpers and layout. Direction: `locate`, `page` (the `Page`
  builder), `messages`, and a pure, tested `page_model::layout`; the button kit moves from
  `silent_typing_button.rs` into `widgets.rs`; a `ScopedCell<T>` replaces the two thread-local
  frame guards. **Done when** the view's modules each hold one of those and its tests pass.
