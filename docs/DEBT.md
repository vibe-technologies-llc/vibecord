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
- [S] **Shared readers for message lists.** Eleven plugins that rewrite events and pages each
  walk `GET channels/*/messages` answers and message events by hand. Direction:
  `routes::listed_messages(response)`, `routes::fetch_message`, `routes::message_in_page` next
  to the route predicates. **Done when** no plugin matches the page's shape itself.
- [M] **A typed saved document.** Seven plugins write and read their `Effect::Save` document by
  hand, each with its own `version` check. Direction: `saved::Document<T: Serialize +
  DeserializeOwned>` with `save` and `restore` taking upgrade functions per older version;
  the stored formats stay byte-compatible. **Done when** the seven use it and their
  saved-state tests (older versions included) pass unchanged.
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
- [S] **Ask `wants_*` once per request.** `PluginHost` asks `wants_request`/`wants_response` to
  decide whether to buffer, then asks again inside `request`/`response`. Direction: an
  `Interest` (the slots that want it) returned by the first call and handed to the second.
  **Done when** each `wants_*` runs once per request, as a test counting calls shows.
- [S] **One message fetch for commands.** The exchange and the control socket each fetch the
  target message of a command with their own window constant. Direction: one
  `fetch::target_message` in the proxy. **Done when** both call it.

## In-client hooks

Each step ends with every hook installing under the gdb harness (`inject.md`) on the installed
Phoenix with the same `inject-status.json`, and a live launch in the test server drawing the
settings page, platform icons and reaction avatars.

- [M] **Shared disassembly helpers.** Ten to thirteen hooks carry their own `decode`,
  `read_word`/`read_i32`, prologue walk-back, slot-call, direct-call and RIP-`lea` target
  readers, `matches_at` and `only()`, and some import them from `platform_icons`, `text_field`
  or `download_trust`. Direction: `hooks/asm.rs`, plus `MainImage::locations_naming` and
  `Located::from_sites` in the engine. **Done when** no hook defines its own copy.
- [M] **Shared FFI helpers.** `Scratch`, click vtables, leaked handlers, the naked-stub frame
  entry, checked function pointers, the 34 `*_ORIGINAL` atomics and the interners are repeated
  per hook. Direction: `hooks/ffi.rs` with `Scratch`, `ClickVtable<D>`, `leaked_handler`, a
  `frame_entry!` macro, a typed `Original<F>` and one bounded interner. **Done when** the hooks
  use them and nothing else changes.
- [S] **Status reasons.** `Located::NotFound` carries no reason, a missing kit reads as
  `Unresolved { ip }`, and `verify` is never used. Direction: `NotFound(reason)`,
  `HookState::Unmet { needs }`, and post-locate checks moved into `verify` or `verify` removed.
  **Done when** `vibecord hooks` names why each hook that did not install did not.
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
