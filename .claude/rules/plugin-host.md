---
paths:
  - crates/vibecord-proxy/src/host.rs
  - crates/vibecord-proxy/src/host/**
---

# The plugin host

`PluginHost` owns every plugin in `vibecord_plugins::builtin()` order as a `HostedPlugin`, each in
a `Slot` with its own `Mutex`, its current `PluginSettings`, an `enabled` flag, an optional `Fault` and a generation,
plus the shared `Session` behind an `RwLock`. A slot is active when enabled and without a fault; only
active slots are asked `wants_*` or run hooks.

- **Runtime control.** `plugins()` / `plugin(id)` report `PluginState`; `set_enabled` flips the
  flag, except that turning off a plugin whose `PluginMeta::required` is set fails with
  `ControlError::Required` (No Track and Hide Client Mods, which the user made mandatory; a fault
  still stops one for the session, per fail-open); `update_setting` validates one value with `PluginSettings::update` and calls `configure`
  again with the result; when that `configure` panics, the old settings are put back and the
  change is refused with `ControlError::FaultedOnSetting`, so a value that breaks the plugin is
  never saved. Both fail with `ControlError`. The `/vibecord` panel drives them
  (`app.md`).
- **Commands.** `message_commands()` lists the `MessageCommand`s of active plugins;
  `run_message_command`, `run_chat_command` and `run_fetched` call `on_message_command`,
  `on_chat_command` and `on_fetched` under the same panic isolation, and return `None` when the
  plugin is off or faulted. They get a clone of the session taken before the call, so a slow
  command (Petpet encoding a GIF) holds no session lock and never stalls the gateway. `timer_fired`, `background_fetched` and
  `open_link` take a clone the same way (a background result may be a large parse, such as
  USRBG's banner list); traffic hooks and `query`, which must be cheap, read under the lock. The dispatches a reply carries go through `pass_on`: every other
  active plugin's `on_dispatch`, in order, as if they had come from Discord (the session
  observes nothing), since a reply builds them from Discord's own copy of the message. Its
  `redraws` go through every active plugin, the replying one too, because they are Discord's copy
  unchanged and the plugin's `on_dispatch` is what draws on it. Those
  `background_fetched` returns go through `pass_after`, only the plugins after the producer:
  such a plugin builds its update from the event as it reached it, which the earlier plugins
  had already rewritten, and running them again would double their work (Message Logger would
  read its own history lines as an edit). So a pushed `MESSAGE_UPDATE` keeps what the other
  plugins do to messages (Blur NSFW's spoilers, Edit Users' names). The host never fetches anything itself: the app and the exchange run
  a plugin's requests between those calls (`app.md`), so no plugin mutex is held while one is in
  flight.
- **Sequence.** `inbound` records the highest gateway `s` it has seen (`last_sequence`), which
  injected dispatches reuse.

- **Effects.** `PluginHost::with_effects` takes an `EffectSink`; `new` uses `NoEffects`, which
  drops them. `Slot::call` calls `take_effects` after the hook, inside the same panic guard, and
  emits each effect to the sink with the plugin's meta, except `Effect::Fetch`, `Effect::Gateway`,
  `Effect::Timer`, `Effect::Socket` and `Effect::TurnOff`, which the host handles or routes to the
  background route the proxy set with `route_background_work` as `BackgroundWork` (dropped with a
  log line when none is set or its queue is full). `Effect::TurnOff` disables the slot at once
  (storing `enabled = false` and cutting its socket, shared with `set_enabled`) and queues
  `BackgroundWork::Switched`, except for a `required` plugin, which stays on with a warning.
  `background_fetched` later hands the results to the
  plugin's `on_background_fetched` under the same guard and returns the dispatches to push.
  `BackgroundWork::Timer` sleeps off the queue and then calls `timer_fired`, which runs the
  plugin's `on_timer` under the same guard if it is still active (effects it queues come out the
  same way).
  `restore(id, saved)` hands a plugin its saved document.
- **Sockets.** `Effect::Socket(Open { port } | Send(text) | Close)` gives a plugin at most one
  WebSocket, to `ws://127.0.0.1:<port>` and nowhere else (there is no host field; the request
  carries only the handshake's headers). Each `Slot` keeps the socket's outgoing queue and a
  serial; `open` goes to the background route and `socket.rs` runs one task per connection,
  which reports `Opened`, `Text` and `Closed` through `socket_event` to `on_socket` under the
  usual guard. Connecting gets 5 s, a write 5 s, an incoming message over 64 KiB closes the
  socket, binary frames are ignored, and a refusal is only a debug line. The outgoing queue
  holds 128 messages; a full one closes the socket. There is no reconnecting: the plugin asks
  again with a timer. Opening again, disabling, a fault and a restart retire the serial, so
  events of an old connection are dropped; a plugin whose socket was closed by being turned off
  hears `Closed` when it is turned on again, and a `Close` it asked for is answered with `Closed`.
- **Panic isolation.** `Slot::call` runs every hook, `configure` and `wants_*` included, under
  `catch_unwind`. A panic records a `Fault` (the hook, and the payload's text when it is a `str` or
  `String`, cut to 200 characters), logs it, returns the hook's fallback (forward, unchanged,
  `false`) and skips the plugin. Traffic never stops.
- **Starting again.** `set_enabled(id, true)` on a faulted plugin builds a fresh one with the
  `set_rebuilder` pair (a constructor by id and the saved document by id, both from the CLI, so the
  host knows no paths), configures it with the slot's current settings and restores it as at launch,
  all under the slot's plugin mutex. The crashed plugin is dropped with whatever it had queued. It
  works once per launch: without a rebuilder, after a second fault or when the fresh one faults,
  it fails with `ControlError::StaysOff` (`PluginState::fault` says so as `can_restart`). Each
  restart raises the slot's generation, which background fetches and timers carry, so results asked
  for by the old plugin never reach the new one.
- **Gating.** Each entry point first asks `wanting(..)` which plugins want the event; with none,
  nothing is parsed, buffered or re-serialised.
- **Inbound.** `inbound` peeks at `op`/`t`/`s` with borrowed `RawValue`s. A dispatch that neither
  `Session::observes` nor any plugin wants is forwarded as the original text. Otherwise the
  session observes it first (so plugins see the real account, even when an earlier plugin
  rewrites what the client sees), then each interested plugin runs in order; `Replace` feeds its
  events through the remaining plugins and they keep the original sequence number.
- **Outbound.** `outbound` handles client-sent commands and `outbound_from_plugin` handles
  commands plugins send through `Effect::Gateway`, sharing one implementation. For a client
  command, every active plugin whose `wants_command(op)` is true gets `on_client_command` (under
  `Slot::call`) before `compress: false` is forced in IDENTIFY and before the first `on_command`
  runs; `outbound_from_plugin` skips `on_client_command`. Command hooks then run in order, and the
  first `SendFlow::Drop` swallows the command.
- **Requests answered after fetching.** `request` returns a `RequestStep`: `Forward`,
  `Respond`, or `Fetch { plugin, fetches }` when a plugin's `on_request` asked for requests.
  The exchange runs them and calls `request_fetched(plugin, ..)`, which hands the results to
  that plugin's `on_request_fetched` and, when it forwards (or is off or faulted by then),
  continues with the plugins after it; `request_after` skips the plugin when its rounds run out.
- **REST.** `request_target` runs first and reports whether a plugin rewrote the path or query;
  each plugin is asked `wants_request_target` with the target as the plugins before it left it.
  `request_headers`, `request` and `response` run the interested plugins in order. In
  `request` the first `RequestFlow::Respond` answers locally and later plugins do not see it.
- **Uploads** (`host/upload.rs`). `upload` asks the plugins that want an upload path in order; the
  first `Respond` or `Stream` takes it, with the slot's generation, and `uploaded` hands that
  plugin the host's answer only while it is active and of the same generation. Otherwise the
  exchange answers `502`.
- **Links.** `open_link` hands a link Phoenix is about to open to every active plugin in order,
  each seeing what the one before it left, and returns the result. It has no `wants_*` gate: it
  runs once per click, never on traffic.
- **In-client requests.** `query`, `act` and `control` all reach the plugin's one `on_control`
  under the same panic guard, and it takes the plugin's effects as a hook would, so a request can
  start background fetches. `query` and `act` pass the question or action as the name with a
  `null` input and answer `null` when the plugin is off, faulted or refuses; `query` reads the
  session under its lock, the other two take a clone. `control` passes the input through, is
  refused (`ControlError::Off`) when the plugin is off or faulted, and returns a plugin's refusal
  as `ControlError::Control` carrying its `ControlRefusal`. A fault keeps the name of the way in
  (`on_query`, `on_action`, `on_control`).
- `enabled()` lists the active plugins, which is what the launch log prints.
