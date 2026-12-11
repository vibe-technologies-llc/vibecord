---
paths:
  - crates/vibecord/src/main.rs
  - crates/vibecord/src/launch.rs
  - crates/vibecord/src/paths.rs
  - crates/vibecord/src/trust.rs
---

# The CLI and the launch loop

## Commands

`run` (the default with no subcommand; arguments after `--` go to Phoenix), `plugins`, `doctor`,
`paths` and `hooks`. Logging goes to stderr through `VIBECORD_LOG` (an `EnvFilter`, default
`info`). Any error is printed by `report` with its `caused by:` chain (`errors.md`), and `run`
exits with Phoenix's own exit code.

## Paths (`paths.rs`)

Config at `<config dir>/vibecord/config.toml`; data under `<local data dir>/vibecord/`:
`authority.key.pem`, `authority.pem`, `trust-bundle.pem`, `inject-status.json`. The control
socket is `$XDG_RUNTIME_DIR/vibecord/control.sock`, or `control.sock` in the data directory when
the platform has no runtime directory. The shim is `libvibecord_shim.so` next to the running `vibecord` binary unless `VIBECORD_SHIM` names it, which
is why `cargo build --workspace`, not `-p vibecord`, is the build.

## `launch::run`, in order

1. Load the config, build the `Surface` from `[surface]`, `phoenix::locate` the install.
2. Refuse with `AlreadyRunning` if any process runs from the install root: a client started
   outside vibecord is not behind the proxy, so the user closes it and vibecord starts it again.
   Refuse with `ShimMissing` before writing anything, and with `StaleShim` when the shim's
   `vibecord-inject-fingerprint:<hash>;` tag differs from the CLI's `FINGERPRINT_TAG`. The hash is
   `vibecord-inject`'s sources (its `build.rs`); both binaries carry it, so `cargo build -p
   vibecord`, which relinks only the CLI, can no longer launch an old shim whose hooks silently
   differ.
3. Load or create the authority, write `authority.pem`, and write `trust-bundle.pem` as the system
   bundle plus the authority. The system bundle is `$SSL_CERT_FILE` if set, else the first of the
   distribution paths in `SYSTEM_BUNDLES`. Both files are written to a `.tmp` sibling and renamed.
4. Build the `PluginHost` from every plugin, each marked on or off. When `[inject]` is on and a client binary is
   found, delete the old `inject-status.json` so a stale report is never read as this launch's.
5. Bind the proxy on `127.0.0.1:0` with a `ConfigFileSettings` store for panel changes, bind
   the control socket (`control.md`), and spawn both. A control socket that fails to bind only
   warns: Phoenix still launches, and only the in-client settings page loses its plugins.
6. Spawn the launcher with `[phoenix] args` then the CLI's extra args, `LD_PRELOAD` = shim
   prepended to any existing value, the `VIBECORD_*` shim variables, `SSL_CERT_FILE` = the bundle,
   `VIBECORD_CONTROL_SOCKET` when the control socket bound, and `VIBECORD_INJECT_CLIENT` /
   `VIBECORD_INJECT_STATUS` only when injecting. `kill_on_drop`.
   When injecting, a task waits up to 90 s for the client's status report and logs how many
   hooks installed, a warning per hook that did not, or a warning that no report came.
7. Wait: Phoenix exiting ends the run; the proxy task ending kills Phoenix (`ProxyStopped`), since
   a client without its proxy would fail every request; `SIGTERM` is forwarded to Phoenix;
   `SIGINT` only logs, because the terminal already delivered it to Phoenix's process group.
   Once Phoenix has exited the control socket file is removed.

The authority and trust bundle are per user and rebuilt every launch; nothing is installed into
the system trust store.
