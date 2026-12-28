---
paths:
  - crates/vibecord/src/effects/toast.rs
  - crates/vibecord/src/launch.rs
  - crates/vibecord/src/launch/windows.rs
  - crates/vibecord/src/launch/windows/**
  - crates/vibecord/src/windows/**
  - crates/vibecord/src/phoenix/windows.rs
  - crates/vibecord-proxy/src/connect.rs
---

# Windows

Windows shares the proxy, the plugins, the config and settings sync with Linux. It has no shim and
no hook engine (`vibecord-shim` and `vibecord-inject` are empty crates there), so what differs is
how Phoenix reaches the proxy, how it trusts it, and where settings are shown.

## Launch (`launch/windows.rs`)

- `launch::run` is shared; each platform's `launch(Session)` starts the client and waits for it.
- `vibecord run` refuses without `--temporary-trust`, which only counts before `--`: an argument
  meant for Phoenix can never grant it. Nothing else turns it on, the config included.
- The install is `%LOCALAPPDATA%\Discord\phoenix-<version>\Discord.exe`. A launcher named by the
  packaging manifest is used only when it stays inside the install and is an `.exe`.
- Phoenix is started directly with `--proxy-server=http://127.0.0.1:<port>`. Another `--proxy-*`
  argument is refused (`ConflictingProxy`).
- One vibecord runs at a time, held by a lock on `%LOCALAPPDATA%\vibecord\run.lock`
  (`Paths::lock`); `doctor` and `sync` read "Discord is open" from it (`Paths::in_use`).
- Ctrl+C, Ctrl+Break, closing the terminal and shutting down stop Phoenix, so the root below is
  removed on each of them. There is no following of updates or restarts, no hand-off, and no
  `hooks` command (`docs/FEATURES.md`).

## `install` and `uninstall` (`windows/install.rs`)

`install` copies `vibecord.exe` to `%LOCALAPPDATA%\vibecord\bin`, where it can update itself
(`update.md`). A running executable cannot be overwritten but can be renamed, so the old one is
moved aside first and deleted by the next install; `uninstall` moves it to the temporary directory. No
shortcut is written, since starting needs the consent flag. `cargo xtask install` still goes
through `cargo install` and gives a copy that does not update itself. `uninstall` also removes the
notification registration below.

## Notices (`effects/toast.rs`)

`Effect::Notify` is printed to the terminal and shown as a toast. A desktop program needs an
application id for one, and vibecord writes no shortcut to carry it, so before the first toast of a
launch it registers `HKCU\Software\Classes\AppUserModelId\Vibecord.Vibecord` with a `DisplayName`
and nothing else. Microsoft documents the key, under `HKEY_LOCAL_MACHINE`, in "Send a local toast
notification from other types of unpackaged apps" (`send-local-toast-other-apps.md`, since taken out
of `MicrosoftDocs/windows-dev-docs`), and its Windows App SDK writes the same key under
`HKEY_CURRENT_USER` (`dev/AppNotifications/AppNotificationUtility.cpp`). There is no
`CustomActivator`, so a click has nothing of vibecord's to start.

Titles and bodies are other people's text. They go in as XML text nodes of a fixed template, never
formatted into it, after control characters are replaced and long text is cut. Toasts are shown in
order by a thread of their own behind a bounded queue, so a stuck notification service never holds
up saving plugin data; one that fails only warns.

## Trust (`launch/windows/trust.rs`)

The authority is `CertificateAuthority::ephemeral`: its key is never written and it expires in
seven days. Its certificate is added to the current user's `ROOT` store for the run, which every
program of that user reads, hence the consent flag. `TemporaryRoot` removes exactly the certificate
it added, on success and on every early return. A killed vibecord leaves it behind, with no key
left anywhere to abuse it; `doctor` lists such leftovers by thumbprint.

## Reaching the proxy (`vibecord-proxy/src/connect.rs`, `launch/windows/peer.rs`)

- `Proxy::run_connect(allow)` serves HTTP `CONNECT` instead of raw TLS. `allow` looks the peer up in
  the TCP table and admits only connections owned by the Phoenix process vibecord started; when
  that cannot be read, the connection is refused.
- An intercepted host on port 443 goes through the same `exchange::serve` as on Linux, and its SNI
  has to match the `CONNECT` host. Any other host is tunnelled untouched, on port 443 only, except
  the surface's `voice_hosts`, which keep whatever port Discord's voice gateway asked for.

## The panel (`launch/windows/panel*`)

- With `[inject] enabled = true` a thread owns a Win32 button and a WebView2 window, both owned by
  Phoenix's window. `sidebar.rs` finds User Settings through UI Automation and places the button
  under the **Phoenix** tab; without it the button sits in the title bar. A panel that fails only
  warns: network plugins keep running.
- The page is bundled in the binary, may navigate nowhere and has a `default-src 'none'` policy. It
  sends only the typed `Event`s in `panel.rs`, which reach the same `Control` as the Linux socket
  (`control.md`); a new page feature adds an `Event`, never a raw `Request`. `open_config` and
  `open_data` carry no path: `panel.rs` takes it from `About` and hands it to `explorer.exe`.
  A **Settings sync** row shows the same line as the Linux page's status (`control.md`) and is
  hidden when sync is not signed in. A setting that differs from its default has a **Default** button, and a crashed plugin shows
  what failed, with **Start again** while it can be.
- `panel.js` lists the plugins that need the Linux renderer in `linux`, and the ones whose Windows
  form differs in `descriptions`. A plugin with a new in-client part goes into one of them.

## Checking

`cargo clippy --workspace --all-targets --target x86_64-pc-windows-msvc` checks this code from
Linux, and `cargo xwin test --target x86_64-pc-windows-msvc` runs its tests under Wine (without the
target it runs the Linux ones). `a_notice_is_only_ever_text` fails there, since Wine has no
`Windows.Data.Xml.Dom.XmlDocument`. CI runs clippy and the tests on Windows
itself, the two ignored `panel::` tests included; those need a desktop with WebView2:
`cargo test --locked -p vibecord 'panel::' -- --include-ignored`.
