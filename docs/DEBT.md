# Architecture debt

Code that works but repeats itself or tangles concerns, found by the December 2026 audit of the
plugin and hook layers. Each entry is a refactor with no change in behaviour unless it says so.

## Plugins

- [M] **One lookup cache for plugins that fetch per id in the background.** Valid Reply, Valid
  User, Message Link Embeds, DeArrow and Who Reacted each keep a bounded result map, a map of
  requests in flight with their time, a budget per event and the "message as last seen" copies
  they push again as `MESSAGE_UPDATE`, written five times with small differences (DeArrow pruned
  its requests only from December 2026). Direction: `background::Lookups<K, V>` (`ask(key, now,
  budget)`, `settle(key, &Fetched) -> Settled { Retry, Found, Refused }`, bounded results) and a
  `Waiting` helper for the pushed copies, then move the five onto them with their tests
  unchanged. **Done when** the five use the shared types and their tests pass as they are.
- [S] **Test helpers for the remaining effects.** `testing::fetches` and `testing::saved` replaced
  the per-plugin copies; tests that pull timers, notices or gateway commands (Questify, Music
  Rich Presence, Relationship Notifier, Better Sessions, Who Reacted) still match `Effect` by
  hand, and the per-round fetch limit is a constant in each plugin. Direction:
  `testing::timers`, `testing::notices`, `testing::gateway`, and one `MAX_FETCHES_PER_ROUND`
  exported from `vibecord-plugin-api`. **Done when** no test module matches `Effect` itself.

## Host and control socket

- [M] **One in-client entry point per plugin.** `on_query`, `on_action` and `on_control` are
  three hooks for one idea (code inside Phoenix asking a plugin something), each with its own
  off and faulted answers in `PluginHost` and the control socket. Direction: fold the first two
  into `on_control(name, input) -> Result<Value, ControlRefusal>`, keep the wire's `query`, `act`
  and `control` ops mapped onto it with today's answers, and update the six implementations.
  **Done when** `Plugin` has one in-client hook and the control tests pass unchanged.
## In-client hooks

Each step ends with every hook installing under the gdb harness (`inject.md`) on the installed
Phoenix with the same `inject-status.json`, and a live launch in the test server drawing the
settings page, platform icons and reaction avatars.

- [S] **The rest of the shared disassembly helpers.** `hooks/asm.rs` now holds `decode`,
  `decode_at`, `decode_following`, `read_word`, `matches_at` and `last_before`, which fifteen hooks used
  to copy. Still per hook: the `call_target` readers (`link_trust`, `open_dm_bubble`,
  `no_call_disconnect`, `text_field`), the `only()` variants (`reaction_avatars`,
  `file_name_toggle`, `gif_favourites`, `open_dm_bubble`, `pin_prompt`), `rip_target`, the
  decoders with a fallback or an instruction limit (`settings_view`, `settings_page`), and the
  helpers other hooks import from `platform_icons` (`function`, `read_usize`, `synced_before`,
  `until_return`, `gpr`) and `download_trust` (`locations_naming`). Direction: move each into
  `asm.rs` where its copies agree, and `locations_naming` into `MainImage`. **Done when** no hook
  imports a disassembly helper from another hook, and a launch installs every hook at the same
  image-relative address as before.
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
- [S] **Known ids in one place.** Plugin ids, setting keys and query names are string literals
  on both sides of the control socket. Direction: `vibecord_control::known`, used by the `META`s,
  the hooks and `config.rs`, with a test tying it to `builtin()`. **Done when** no hook spells a
  plugin id or key itself.
- [M] **Split the settings view.** `hooks/settings_view.rs` (about 2500 lines) mixes locating,
  page building, translation helpers and layout. Direction: `locate`, `page` (the `Page`
  builder), `messages`, and a pure, tested `page_model::layout`; the button kit moves from
  `silent_typing_button.rs` into `widgets.rs`; a `ScopedCell<T>` replaces the two thread-local
  frame guards. **Done when** the view's modules each hold one of those and its tests pass.
