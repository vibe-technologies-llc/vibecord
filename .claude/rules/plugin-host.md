---
paths:
  - crates/vibecord-proxy/src/host.rs
---

# The plugin host

`PluginHost` owns the enabled plugins in `vibecord_plugins::builtin()` order, each in a `Slot`
with its own `Mutex` and a `faulted` flag, plus the shared `Session` behind an `RwLock`.

- **Panic isolation.** `Slot::call` runs every hook, `configure` and `wants_*` included, under
  `catch_unwind`. A panic marks the slot faulted, logs it, returns the hook's fallback (forward,
  unchanged, `false`) and skips the plugin for the rest of the session. Traffic never stops.
- **Gating.** Each entry point first asks `wanting(..)` which plugins want the event; with none,
  nothing is parsed, buffered or re-serialised.
- **Inbound.** `inbound` peeks at `op`/`t`/`s` with borrowed `RawValue`s. A dispatch that neither
  `Session::observes` nor any plugin wants is forwarded as the original text. Otherwise the
  session observes it first (so plugins see the real account, even when an earlier plugin
  rewrites what the client sees), then each interested plugin runs in order; `Replace` feeds its
  events through the remaining plugins and they keep the original sequence number.
- **Outbound.** `outbound` forces `compress: false` in IDENTIFY, because the bridge owns
  compression, then runs command hooks in order; the first `SendFlow::Drop` swallows the command.
- **REST.** `request_headers`, `request` and `response` run the interested plugins in order. In
  `request` the first `RequestFlow::Respond` answers locally and later plugins do not see it.
- `enabled()` lists the plugins not faulted, which is what the launch log prints.
