# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

## What this is

vibecord is a Vencord-style client mod for **Discord Phoenix**, Discord's native Rust/GPUI client (installed by the
Discord launcher as `~/.config/discord/phoenix-<version>/`, distribution `phoenix`). Phoenix has no JavaScript layer
to patch, so vibecord works at two layers. The **network layer** (always on) puts a local TLS-intercepting proxy
between the client and Discord and runs plugins on REST and gateway traffic. The **injection layer** (`[inject]`, on by
default) loads an inline-hook engine into the client process for integration the wire cannot reach: a **vibecord**
row in Phoenix's own settings sidebar whose page shows vibecord's status and in-client switch, then every plugin as a
native switch row in a two-column grid, each opening a view of its own settings (drawn with Phoenix's own GPUI
functions, changes sent over the control socket), theming later. Plugin settings and the context-menu entries
still ride the network layer as a virtual Discord application the proxy answers itself (`/vibecord`, **Apps ▸** on
messages). Neither layer depends on any address, offset or symbol
inside the stripped binary; hooks find their targets at startup by the strings they use and by what they do.

**Linux** has both layers. **Windows** has the network layer and, in place of the injection layer, a WebView2 settings
panel laid over Phoenix; features that need Phoenix's renderer are Linux only. macOS was ruled out by the user
(re-signing Discord breaks its updater).

## How a launch works on Linux

1. `vibecord run` loads `~/.config/vibecord/config.toml` (versioned, migrated), builds the `Surface`, finds the newest
   `phoenix-*` install and refuses if Phoenix is already running.
2. It loads or creates the authority key (`~/.local/share/vibecord/authority.key.pem`, 0600), builds a CA certificate
   **name-constrained to the intercepted domains**, and writes `trust-bundle.pem` = system roots + that CA.
3. It starts the proxy on `127.0.0.1:<ephemeral>` and the control socket at `$XDG_RUNTIME_DIR/vibecord/control.sock`
   (owner-only), and spawns Phoenix's launcher with `LD_PRELOAD=libvibecord_shim.so`,
   `SSL_CERT_FILE=<trust bundle>` and the `VIBECORD_*` variables (`vibecord-surface/src/lib.rs`, plus
   `VIBECORD_CONTROL_SOCKET` from `vibecord-control`).
4. Inside Phoenix the shim maps intercepted host names to the sentinel `127.86.67.1` in `getaddrinfo`, and rewrites
   `connect` to `sentinel:443` into `127.0.0.1:<proxy port>`. It stays inert in any process outside the install root.
5. The proxy reads the SNI, issues a leaf, terminates TLS (ALPN `http/1.1` only), opens one upstream TLS connection per
   client connection (webpki roots), and runs REST hooks. WebSocket upgrades to gateway hosts are bridged frame by
   frame through the plugin host; any other upgrade is relayed raw.

## How a launch works on Windows

`vibecord run --temporary-trust` shares steps 1 and 5 but preloads nothing. It makes an authority whose key stays in
memory, trusts it in the current user's root store until Phoenix exits, and starts `Discord.exe` with
`--proxy-server` pointing at the proxy, which then speaks `CONNECT` and admits only that Phoenix's
processes. The panel is a Win32 button and a WebView2 window the launcher owns. `.claude/rules/windows.md` has the design.

## Crates

| Crate | Role |
| --- | --- |
| `vibecord` | CLI (`run`, `plugins`, `doctor`, `paths`, `hooks`, `install`, `uninstall`, `update`): config and its panel writer, install discovery, trust bundle, launch loop, the menu and start-at-login entries that start Discord through vibecord |
| `vibecord-surface` | Every Phoenix-specific fact (hosts, gateway query names, compressions) as overridable data |
| `vibecord-inject` | x86-64 inline-hook engine loaded into the client for inline UI integration (on by default) |
| `vibecord-proxy` | Authority, TLS interception, REST exchange, gateway bridge and codecs, `PluginHost`, the vibecord application (`app/`), the control socket server (`control.rs`) |
| `vibecord-control` | The control socket's line protocol, the blocking client in-client code uses to list and change plugins, and the ids both sides name (`known`) |
| `vibecord-shim` | `cdylib` preloaded into Phoenix on Linux; redirects `getaddrinfo` and `connect`, and refuses the local RPC server's `bind` for No RPC; the only `unsafe` FFI lives in `src/interpose.rs` |
| `vibecord-plugin-api` | The `Plugin` trait, typed events, `Session` model, settings schema |
| `vibecord-plugins` | Built-in plugins, registered in `builtin()` in `src/lib.rs` |
| `vibecord-xref` | Dev tool: cross-references and disassembly for the stripped client binary when authoring hooks |
| `vibecord-sync` | What the settings-sync client and server share: wire types, the end-to-end envelope, the three-way merge, an HTTPS client |
| `vibecord-update` | Finds the newest commit that passed CI, builds it for this machine's CPU and installs it |
| `vibecord-installer` | An egui window and CLI over `vibecord-update` |
| `vibecord-server` | The self-hosted settings-sync server: Discord OAuth sign-in, encrypted settings per allowed account (`docs/sync-server.md`) |
| `website/` | Not a crate: the public site, built by `build.py` with the plugin list from `README.md`, and the files that deploy it with the sync server (`docs/website.md`) |
| `xtask` | `cargo xtask install` (alias in `.cargo/config.toml`): builds `vibecord` and `vibecord-shim` together, then runs `vibecord install`; on Windows installs the CLI through Cargo |

## Invariants

- **Update resilience comes from never depending on the binary's internals.** No offsets, signatures or symbol
  names of Discord code anywhere; vibecord hooks only libc, TLS and Discord's wire protocol,
  and on Windows uses the client's own proxy option, the certificate store and UI Automation.
- **Phoenix knowledge lives in `vibecord-surface` (plus `phoenix.rs`, `handoff.rs`, `doctor.rs` and `launch/windows/` in the CLI)**, and the user can
  override it through the `[surface]` config section without a rebuild. The proxy and plugins never hard-code Discord
  hosts or query parameter names.
- **Fail open.** Unknown gateway encodings or compressions, non-JSON bodies, unparseable payloads and non-gateway
  WebSockets are relayed untouched. A panicking plugin is disabled for the session and traffic continues.
- **An update is expected, not exceptional.** vibecord follows Phoenix into a version it installs while running, and a
  client that crashes right after starting with hooks is started again without them
  (`.claude/rules/inject-updates.md`).
- **Every compatibility assumption has a `vibecord doctor` probe.** A new assumption about Phoenix gets a new probe.
- **Plugins only see typed events** (`Dispatch`, `GatewayCommand`, `RestRequest`, `RestResponse`, `Session`,
  `MessageInvocation`), so transport changes are absorbed in the proxy.
- **The config file is the user's.** vibecord writes it only for a change the user makes with `vibecord plugins`, on
  the `/vibecord` panel or through the control socket, for a plugin turning itself off after one send because the user
  asked for that with `one_send`, or for one that settings sync the user signed into brings from their other machines,
  one key at a time with comments kept.
- **Sync servers learn nothing but the Discord user id.** Settings are sealed on the machine with a key from the
  user's passphrase; the server holds ciphertext and token hashes (`.claude/rules/sync.md`).

## Commands

```sh
cargo build --workspace            # builds the shim too; `-p vibecord` alone leaves libvibecord_shim.so stale or missing
cargo test --workspace
cargo test -p vibecord-plugins message_logger::tests::edits_show_history_and_survive_deletion
cargo test -p vibecord-proxy --test end_to_end
cargo clippy --workspace --all-targets
cargo clippy --workspace --all-targets --target x86_64-pc-windows-msvc   # the Windows code, from Linux
rust-formatter .                   # never cargo fmt
python3 -I .claude/hooks/no_comments.py --all   # no comments in *.rs or *.toml
./target/debug/vibecord doctor     # checks the installed Phoenix against every assumption
./target/debug/vibecord plugins    # lists plugins, state and values; [ids…] [--enabled] narrow it
./target/debug/vibecord plugins set <id> <key> <value>   # also enable <id>, disable <id>, reset <id> <key>
./target/debug/vibecord hooks      # in-client hooks and whether each installed at the last launch
./target/debug/vibecord hooks --check <client>   # try every hook on a client file without starting it
./target/debug/vibecord hooks --retry            # use hooks again after crashes held them back
./target/debug/vibecord-xref --binary <client> string-refs <text>   # find the code behind a string
./target/debug/vibecord run -- <phoenix args>
./target/debug/vibecord install    # copy to ~/.local/share/vibecord/bin and take over Discord's menu entry
./target/debug/vibecord update     # build and install the newest commit that passed CI; --check only looks, --back returns
cargo run -p vibecord-installer    # the installer window; also install, check, uninstall
cargo xtask install                # release build of vibecord and the shim, then `vibecord install` (xtask/)
./target/debug/vibecord sync login https://<server>   # sign in to settings sync; also status, now, exclude, include, devices, passphrase, logout
./target/debug/vibecord-server --config <file>        # the sync server (docs/sync-server.md)
python3 -I website/build.py <directory>               # build the website
website/deploy/deploy.sh <user@host>                  # deploy the website and the sync server (docs/website.md)
```

CI (`.github/workflows/ci.yml`) runs on every push to `main` and every pull request: the format and comment checks, then
clippy with warnings denied, the build and the tests on Linux and on Windows. A push to `main` that passes is what every installed copy updates
itself to (`.claude/rules/update.md`).

`VIBECORD_LOG` takes an `EnvFilter` (`VIBECORD_LOG=info,vibecord_proxy=debug`). `VIBECORD_SHIM` overrides the shim path.

## Rules and skills

| File | Covers |
| --- | --- |
| `.claude/rules/style.md` | Comments, layout, imports, edition, sync primitives, where `unsafe` lives, lints (always loaded) |
| `.claude/rules/errors.md` | Error enums, sources and `Display`, what may stop a launch (always loaded) |
| `.claude/rules/roadmap.md` | How `docs/ROADMAP.md` and its lists are kept (always loaded) |
| `.claude/rules/dependencies.md` | Workspace dependencies, versions, features, pure-Rust choices |
| `.claude/rules/launch.md` | The CLI commands, paths, trust bundle and the launch loop |
| `.claude/rules/update.md` | The installer, building from source for this machine, the in-client updater |
| `.claude/rules/windows.md` | The Windows launch: temporary trust, the `CONNECT` proxy, the settings panel, what is Linux only |
| `.claude/rules/config.md` | Config versioning, migrations, sections and strictness |
| `.claude/rules/surface.md` | What Phoenix was observed to do, where that knowledge lives, how overrides work |
| `.claude/rules/doctor.md` | The `vibecord doctor` probes and their verdicts |
| `.claude/rules/shim.md` | The preload contract: sentinel scheme, environment, install-root gate |
| `.claude/rules/proxy-authority.md` | The name-constrained CA, leaves and the crypto provider |
| `.claude/rules/proxy-rest.md` | TLS termination, REST body handling, upgrades, the end-to-end test |
| `.claude/rules/proxy-gateway.md` | Gateway bridging decisions and the zstd/zlib re-framing |
| `.claude/rules/plugin-host.md` | Plugin order, panic isolation, gating, session updates, runtime on/off and settings |
| `.claude/rules/app.md` | The virtual vibecord application: `/vibecord` panel, Apps menu commands, interactions, saving |
| `.claude/rules/control.md` | The local control socket between in-client code and the plugin host: protocol, binding, saving |
| `.claude/rules/plugins.md` | Writing a plugin: hooks, gating, settings, session, tests |
| `.claude/rules/builtin-plugins.md` | What each built-in plugin does and the conventions they share |
| `.claude/rules/inject.md` | The in-client hook engine, its loading gate and what real hooks attach to |
| `.claude/rules/inject-updates.md` | How hooks are found and kept safe across Phoenix updates, the crash guard, the newest build's facts |
| `.claude/rules/sync.md` | Settings sync: privacy and security model, login, envelope, merge, when it runs |

| Skill | Use |
| --- | --- |
| `.claude/skills/phoenix-update/` | Procedure when a Phoenix update breaks something |
| `.claude/skills/live-check/` | Exercising the real launch path without restarting the user's Discord |
| `.claude/skills/phoenix-hook-dev/` | Authoring or repairing an in-client hook against the running client |

Open work is in `docs/ROADMAP.md`, an index of the lists under `docs/`.
