---
paths:
  - crates/vibecord-shim/**
  - crates/vibecord-surface/src/lib.rs
---

# The preload shim

The shim is a `cdylib` loaded into Phoenix with `LD_PRELOAD`. It exports `getaddrinfo`, `connect` and `bind` and forwards to
the next definitions found with `dlsym(RTLD_NEXT, ..)`.

- **Contract with the launcher:** `VIBECORD_PROXY_PORT`, `VIBECORD_INTERCEPT` (comma-separated `HostPattern`s, invalid
  ones skipped), `VIBECORD_TARGET_ROOT` and, only when injecting, `VIBECORD_INJECT_CLIENT`. The names and the sentinel
  live as constants in `vibecord-surface/src/lib.rs` so both sides share them.
- **Refusing Discord's local RPC server:** while a plugin whose `refuses_local_rpc` is true (No RPC) is on at launch,
  the launcher also sets `VIBECORD_REFUSE_SOCKET_PREFIX` and `VIBECORD_REFUSE_PORTS` from the surface's `local_rpc`,
  and otherwise removes both. `bind` then fails with `EADDRINUSE`, which the client reads as every slot being taken, for
  an `AF_UNIX` path or abstract name whose last component starts with the prefix, and for an `AF_INET` or `AF_INET6`
  loopback or unspecified address on one of the ports, whatever the socket's type. The decision is in `refusal.rs`,
  behind the same install-root gate, and does not depend on the proxy being alive. An address longer than a
  `sockaddr_storage` is not read and goes to the kernel.
- **Sentinel scheme:** an intercepted name resolves (through the real `getaddrinfo`, so glibc owns the allocation that
  `freeaddrinfo` releases) to `127.86.67.1`; `connect` to that address on port 443 is rewritten to the proxy port. An
  `AF_INET6`-only hint is widened to `AF_UNSPEC` so the IPv4 sentinel still resolves.
- **Install-root gate:** the shim activates only when `/proc/self/exe` lies inside `VIBECORD_TARGET_ROOT` or inside a
  sibling `phoenix-<version>` directory (`path_in_install`). Phoenix installs an update beside the old version and
  restarts itself into it with the environment it has, so an exact root would leave every updated client without
  plugins and offline, its trust bundle still naming vibecord's authority.
  `/proc/self/exe` has no symlinks in it, so `phoenix::locate` resolves the install root first; a
  `~/.config/discord` behind a symlink otherwise leaves the redirect off without a word.
  Children Phoenix spawns (browsers, `xdg-open`) inherit `LD_PRELOAD` but stay untouched, while Phoenix's own helpers
  under `lib/discord-phoenix/` are covered.
- All decisions are in safe code (`redirect.rs` and `refusal.rs`, unit-tested); `interpose.rs` only converts between C and Rust.
- **A dead proxy is not used:** at its first use the shim connects to the proxy port once, and when that is refused it
  stays out of the way (and `boot.rs` loads no hooks), so a client that outlives vibecord and restarts itself goes to
  Discord directly.
- `boot.rs` holds the `.init_array` entry that starts the hook engine; its gate is in `inject.md`.
- Linux only; Windows reaches the proxy through `--proxy-server` instead (`windows.md`).
