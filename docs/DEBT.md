# Architecture debt

Code that works but repeats itself or tangles concerns, found by the December 2026 audit of the
plugin and hook layers. Each entry is a refactor with no change in behaviour unless it says so.

## In-client hooks

Each step ends with every hook installing under the gdb harness (`inject.md`) on the installed
Phoenix with the same `inject-status.json`, and a live launch in the test server drawing the
settings page, platform icons and reaction avatars.

- [S] **Disassembly helpers that are still doubled.** Exact copies left over: `is_slot_call` in
  several hooks, `silent_typing_button::slot_target` (`asm::slot_call_target`),
  `settings_view::stub_target` (`asm::behind_thunk`) and `pin_prompt::callee`
  (`message_menu::call_target`). **Done when** each exists once, in `asm.rs`, and
  `vibecord hooks --check` prints the same addresses.
- [M] **Shared FFI helpers.** `Scratch`, click vtables, leaked handlers, the naked-stub frame
  entry, checked function pointers, the 34 `*_ORIGINAL` atomics and the interners are repeated
  per hook. Direction: `hooks/ffi.rs` with `Scratch`, `ClickVtable<D>`, `leaked_handler`, a
  `frame_entry!` macro, a typed `Original<F>` and one bounded interner. **Done when** the hooks
  use them and nothing else changes.
- [S] **Status reasons.** A hook that is not found now lists its missing parts (`parts.rs`), but one
  whose kit or companion hook is missing still reads as `Unresolved { ip }`, and `verify` is
  never used. Direction: `HookState::Unmet { needs }`, and `verify` removed or given the
  post-locate checks. **Done when** `vibecord hooks` names the hook or kit such a hook waits on.
- [M] **One control-socket worker for hooks.** Sixteen hooks each refresh their answer over the
  control socket with their own thread, client and freshness rules (the message menu waits up to
  150 ms on render). Direction: one worker with one kept `Client`, a `Feed<T>` (question,
  freshness, non-blocking `latest()`, redraw on change) and `fire()` for one-shot actions;
  `is_switched_on` honours `SettingView::shown`. **Done when** the hooks read feeds and no
  render waits on the socket.
- [M] **Kits resolved once, before install.** Shared kits are found lazily inside `locate`,
  cached in `OnceLock<Option<Kit>>` (which keeps a failure), and hooks depend on each other's
  installs only by order. Direction: `Hook::requires()`, a `kits::resolve(&MainImage)` pass
  before install, `locate` free of side effects, and a test that `requires` names only earlier
  hooks. **Done when** install order is checked and no kit caches a failure.
- [M] **Split the settings view.** `hooks/settings_view.rs` (about 2500 lines) mixes locating,
  page building, translation helpers and layout. Direction: `locate`, `page` (the `Page`
  builder), `messages`, and a pure, tested `page_model::layout`; the button kit moves from
  `silent_typing_button.rs` into `widgets.rs`; a `ScopedCell<T>` replaces the two thread-local
  frame guards. **Done when** the view's modules each hold one of those and its tests pass.
