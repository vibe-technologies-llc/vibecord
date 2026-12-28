---
paths:
  - crates/vibecord/src/main.rs
  - crates/vibecord/src/launch.rs
  - crates/vibecord/src/launch/linux.rs
  - crates/vibecord/src/paths.rs
  - crates/vibecord/src/trust.rs
  - crates/vibecord/src/install.rs
  - crates/vibecord/src/handoff.rs
  - crates/vibecord/src/plugins.rs
---

# The CLI and the launch loop

This is the Linux launch. `launch.rs` holds what both platforms share (config, sync, plugins, the
proxy) and `launch/linux.rs` the client's start and the wait; Windows is in `windows.md`.

## Commands

`run` (the default with no subcommand; arguments after `--` go to Phoenix), `plugins`, `doctor`,
`paths`, `hooks`, `install`, `uninstall`, `update` (`update.md`) and `sync` (`login`, `status`,
`now`, `devices`, `passphrase`, `logout`; `sync.md`). Logging goes to stderr through `VIBECORD_LOG` (an `EnvFilter`, default
`info`, and `error` for `hooks` and `doctor`, whose answer is their output).

`run` also writes the same events, without colour codes, to `vibecord.log` (`log_file.rs`, 0600 on
Unix, at most 4 MiB and then one line saying it is full), after moving the last launch's to
`vibecord.previous.log`. Events are held in memory until the launch is certain: a second `run` that
hands over to a running client never touches the files, and on Unix a lock on the log keeps any
other vibecord from moving one still being written. A launch that stops with an error opens the log
too, unless a vibecord is serving, records the error and names the file. A log that cannot be
opened only warns.

`hooks --check [CLIENT]` tries every hook on a client file without
starting it, and `hooks --retry` forgets the crashes that held the hooks back (`inject-updates.md`). Any error is printed by `report` with its `caused by:` chain (`errors.md`), and `run`
exits with Phoenix's own exit code.

## `plugins` (`plugins.rs`)

`plugins [ids…] [--enabled]` prints each plugin with the values the next launch uses
(`Config::settings_for`; an off plugin with invalid settings shows its defaults, an on one fails as
the launch would), marking those that differ from the default. A `.secret()` setting reads `set` or
`empty`. `plugins enable|disable <id>`, `set <id> <key> <value>` and `reset <id> <key>` check the
value against the compiled-in specs without loading the config, so a broken value can still be
fixed. A choice is named by value or label in any case; a list is comma-separated, `""` clearing it.
On Unix, when the control socket accepts a connection, the change is sent to the running vibecord,
which applies and saves it; `reset` sends the default and then removes the key from the file.
Otherwise `ConfigFileSettings` writes the file and the change applies at the next launch, which is
always the case on Windows. No plugin id may equal a verb (a test checks).

## Paths (`paths.rs`)

Config at `<config dir>/vibecord/config.toml`; data under `<local data dir>/vibecord/`:
`authority.key.pem`, `authority.pem`, `trust-bundle.pem`, `inject-status.json`, `inject-cache.json`
(the hook engine's scan cache, `inject.md`), `inject-crashes.json` (the crash guard), `plugins/<id>.json`
for each plugin's saved document, `sync.json` for the settings-sync profile (0600, `sync.md`; `sync.lock` guards its writes), `vibecord.log` and
`vibecord.previous.log`, and `bin/` for the installed copy. The menu entry `install` writes is `<data dir>/applications/discord.desktop`;
Phoenix's own start-at-login entry is `<config dir>/autostart/discord.desktop`. The control
socket is `$XDG_RUNTIME_DIR/vibecord/control.sock`, or `control.sock` in the data directory when
the platform has no runtime directory. The shim is `libvibecord_shim.so` next to the running `vibecord` binary unless `VIBECORD_SHIM` names it, which
is why `cargo build --workspace`, not `-p vibecord`, is the build.

## `launch::run`, in order

1. Load the config, build the `Surface` from `[surface]`, `phoenix::locate` the install.
2. If any process runs from the install root and vibecord's control socket answers a `List`
   within 250 ms, the client is already vibecord's: hand this launch's extra arguments (those
   after `--`, not `[phoenix] args`) to it the way a second Phoenix would (`handoff.rs`, the
   protocol in `surface.md`) and exit 0 without starting anything. So a `discord://` link
   clicked while Discord runs navigates the running client, and opening Discord again from the
   menu hands off `[]`. A hand-off that fails (no `app.port`, a refusal) only warns and drops the
   arguments. vibecord never starts a second Phoenix for this itself. Otherwise refuse with `AlreadyRunning`: a client started
   outside vibecord is not behind the proxy, so the user closes it and vibecord starts it again.
   Refuse with `ShimMissing` before writing anything, and with `StaleShim` when the shim's
   `vibecord-inject-fingerprint:<hash>;` tag differs from the CLI's `FINGERPRINT_TAG`. The hash is
   `vibecord-inject`'s sources (its `build.rs`); both binaries carry it, so `cargo build -p
   vibecord`, which relinks only the CLI, can no longer launch an old shim whose hooks silently
   differ.
   A newer vibecord that was built but not installed yet is installed here, and started in this
   one's place (`update.md`). Then the log file is opened.
3. When settings sync is set up (`sync.json` exists), sync once (5 s, failing open) and reload
   the config if that wrote anything, so changes from other machines apply in this launch.
   Resolve every plugin as on or off from the config, and add the `intercept_hosts` of those
   that are on to the surface (`Surface::intercept_also`), so the authority's name constraints
   and the shim's host list below include them.
4. Load or create the authority, write `authority.pem`, and write `trust-bundle.pem` as the system
   bundle plus the authority. The system bundle is `$SSL_CERT_FILE` if set, else the first of the
   distribution paths in `SYSTEM_BUNDLES`. Both files are written to a `.tmp` sibling and renamed.
5. Build the `PluginHost` from those plugins with the effect queue (`effects.rs`): a task that
   writes `Effect::Save` documents through a `.json.tmp` sibling and a rename, and sends
   `Effect::Notify` to `org.freedesktop.Notifications` over the session bus (zbus). It takes
   whatever is queued at once and writes only the newest `Save` of each plugin in it (`coalesce`),
   so a burst of edits costs one write. A failed save gives one notice per plugin and launch,
   naming the plugin and the cause. Notices go out in order; with no session bus it warns
   once and drops them. Then `restore_all` hands each plugin its saved
   document; one that is unreadable or not JSON only warns. When `[inject]` is on and a client binary is
   found, delete the old `inject-status.json` so a stale report is never read as this launch's.
6. Bind the proxy on `127.0.0.1:0` with a `ConfigFileSettings` store for panel changes, bind
   the control socket (`control.md`), and spawn both. A control socket that fails to bind only
   warns: Phoenix still launches, and only the in-client settings page loses its plugins.
7. Spawn the launcher with `[phoenix] args` then the CLI's extra args, `LD_PRELOAD` = shim
   prepended to any existing value, the `VIBECORD_*` shim variables, `SSL_CERT_FILE` = the bundle,
   `VIBECORD_CONTROL_SOCKET` when the control socket bound, and `VIBECORD_INJECT_CLIENT`,
   `VIBECORD_INJECT_STATUS` and `VIBECORD_INJECT_CACHE` only when injecting. `kill_on_drop`.
   When injecting, a task waits up to 90 s for the client's status report and logs how many
   hooks installed, a warning per hook that did not, or a warning that no report came.
   When vibecord is installed (`install::installed_binary`), a task points Phoenix's
   start-at-login entry at the installed copy every 2 s while Phoenix runs, and once more after
   it exits (see below); at the first failure it warns and stops trying.
8. With sync set up, a task syncs whenever the file's plugin settings differ from the last
   synced ones (checked every 30 s), and once more after Phoenix exits.
   Wait: Phoenix exiting ends the run, unless it restarted itself (next section); the proxy task ending kills Phoenix (`ProxyStopped`), since
   a client without its proxy would fail every request; `SIGTERM` is forwarded to Phoenix;
   `SIGINT` only logs, because the terminal already delivered it to Phoenix's process group.
   Once Phoenix has exited the control socket file is removed, if it is still this launch's (its inode), since another
   vibecord may have bound it meanwhile. Last, a newer vibecord built during the run is installed.

## When Phoenix restarts or crashes (`restart.rs`, `crash_guard.rs`)

Phoenix updates itself while it runs: about 37 seconds after the start it asks the feed, puts the new version in a
sibling `phoenix-<version>`, and on the download button starts `bin/discord-phoenix --phoenix-linux-relaunch <pid>
<new client> 0` and exits; the helper then starts the new client with the environment it inherited and the old directory
goes. So when the child exits, `follow_restarts` looks for a successor (the same client file in this or a sibling
install, started with this launch's proxy port) for a second and stays with it, proxy and control socket included,
until none is left. Seen (December 2026) updating 2.0.101652 to 2.0.101989 through vibecord.

A client that dies of a crash signal within 60 seconds of a launch with hooks is started again without them at once; the
rest is in `inject-updates.md`.

The authority and trust bundle are per user and rebuilt every launch; nothing is installed into
the system trust store.

## `install` and `uninstall` (`install.rs`)

`install` checks that the shim next to the running `vibecord` carries this CLI's fingerprint,
copies both into `<local data dir>/vibecord/bin/` (each through a `.vibecord-new` sibling and a
rename, so a copy that is running keeps its old inode), and writes
`<data dir>/applications/discord.desktop`. That file shadows the distribution's own
`discord.desktop` by name, so the menu entry and the `x-scheme-handler/discord` handler start
`<bin>/vibecord run -- %u`; Phoenix takes a `discord://` link as a bare argument. Its Exec path
is quoted and escaped per the Desktop Entry spec (`exec_argument`) only when it holds a reserved
character: `xdg-open`'s generic path (no `XDG_CURRENT_DESKTOP`) takes the first word of `Exec`
literally, quotes included, fails `command -v` on a quoted path, and falls through to the
distribution's `/usr/share/applications/discord.desktop`, starting Discord without vibecord.
Firefox keeps no handler for `discord://` until the user picks one, then launches it through
GIO, which honours the shadowing. Plasma's `kioclient exec` hands `discord://` links to the
web browser instead of any desktop entry. The entry carries
`X-Vibecord-Managed=true`: `install` refuses (`ForeignEntry`) to replace a `discord.desktop` there
without it, and `uninstall` removes the entry only when it has it, plus the two installed files.
Running `install` again after a rebuild updates the copy; the `menu-entry` doctor probe fails
when the entry points at a copy that is gone.

`cargo xtask install` (`xtask/`, aliased in `.cargo/config.toml`) is the one-step path from a
checkout: it builds `-p vibecord -p vibecord-shim` together (`--locked`, release unless
`--debug`), so the shim's fingerprint always matches, then runs that build's `vibecord install`
from `$CARGO_TARGET_DIR` or `target/`. Seen working (December 2026) against a throwaway
`HOME`/`XDG_DATA_HOME`: both files copied to `<data>/vibecord/bin/` and the menu entry written.

## Start at login (`autostart.rs`)

Phoenix 2.0.101321's System page switch "Automatically open Discord when your computer starts
up" writes `~/.config/autostart/discord.desktop` with `Exec=/usr/share/discord/discord` (the
distribution's launcher, worked out at runtime, not a string in the binary) and no arguments,
deletes it when turned off, and **writes it again about six seconds into every launch** while
the switch is on. So editing it once at `install` would be undone at the next start. Instead
`install` and every launch through an installed vibecord replace its `Exec` with
`"<bin>/vibecord" run` (plus `-- <args>` when Phoenix's line had any) and keep Phoenix's line in
`X-Vibecord-Original-Exec`; an entry that already has that key is left alone, so the 2 s poll
writes only after Phoenix has rewritten the file. Phoenix's switch still reads on with the
entry redirected, and turning it off still deletes it. `uninstall` puts the original `Exec`
back and drops the key, leaving the file as Phoenix wrote it. The `autostart` doctor probe
reports which state the entry is in and warns when another `.desktop` in that directory starts
a `discord` program, which would mean Phoenix changed the file name.
