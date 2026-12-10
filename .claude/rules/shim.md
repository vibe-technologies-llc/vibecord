---
paths:
  - crates/vibecord-shim/**
---

# The preload shim

The shim is a `cdylib` loaded into Phoenix with `LD_PRELOAD`. It exports `getaddrinfo` and `connect` and forwards to
the next definitions found with `dlsym(RTLD_NEXT, ..)`.

- **Contract with the launcher:** `VIBECORD_PROXY_PORT`, `VIBECORD_INTERCEPT` (comma-separated `HostPattern`s, invalid
  ones skipped) and `VIBECORD_TARGET_ROOT`. The constants live in `vibecord-surface` so both sides share them.
- **Sentinel scheme:** an intercepted name resolves (through the real `getaddrinfo`, so glibc owns the allocation that
  `freeaddrinfo` releases) to `127.86.67.1`; `connect` to that address on port 443 is rewritten to the proxy port. An
  `AF_INET6`-only hint is widened to `AF_UNSPEC` so the IPv4 sentinel still resolves.
- **Install-root gate:** the shim activates only when `/proc/self/exe` lies inside `VIBECORD_TARGET_ROOT`.
  Children Phoenix spawns (browsers, `xdg-open`) inherit `LD_PRELOAD` but stay untouched, while Phoenix's own helpers
  under `lib/discord-phoenix/` are covered.
- All decisions are in safe code (`redirect.rs`, unit-tested); `interpose.rs` only converts between C and Rust.
- Linux only; other platforms need their own injection (see `ROADMAP.md`).
