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
  removed on each of them. There is no hand-off and no `hooks` command.

## Phoenix's processes, restarts and updates (`clients.rs`, `job.rs`, `follow.rs`)

- Phoenix is created suspended, put in a job object and only then resumed, so every process it
  starts is in the job too. `Clients::members` gives each a `Role` by its resolved path, compared by
  whole components: `Client` (the launcher's file in this or a sibling `phoenix-<version>`),
  `Helper` (another program in one of those), `Updater` (elsewhere in the Discord directory) and
  `Stranger` (anything else, such as a browser a link opened). Only `Client` and `Helper` count as
  Phoenix's: they alone may use the proxy, and they alone are ever stopped. A client started
  outside vibecord is not in the job, so neither applies to it.
- The job allows breakaway, since without it a process that asks for it fails to start, and it has
  no kill-on-close, which would take the browser along. `Clients` stops Phoenix's processes when
  dropped, before the root is removed; a killed vibecord leaves Phoenix running, without a proxy.
- When the client vibecord started exits, `follow::Course` decides from what is left in the job,
  every 500 ms. No client: the run ends after 2 s, or after 30 s while a helper or updater still
  runs. A client with a window: vibecord stays with it and the panel moves to its process. A
  client that has had a window for 3 s and whose command line lacks this launch's
  `--proxy-server` is replaced with the newest install, at most three times a run; after that, or
  when the command line cannot be read, it is left alone.
- vibecord's own update is installed after all of this, once no client is left.
- How Phoenix's Windows updater restarts it has not been observed. A client started outside the job
  is not followed: the run ends and the root goes, and that client works without vibecord unless it
  kept the proxy argument.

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
  the TCP table and admits only connections owned by one of Phoenix's processes in the job (above).
  It holds the process open while it checks and then looks the owner up again, so a reused process
  id cannot pass; when anything cannot be read, the connection is refused.
- An intercepted host on port 443 goes through the same `exchange::serve` as on Linux, and its SNI
  has to match the `CONNECT` host. Any other host is tunnelled untouched, on port 443 only, except
  the surface's `voice_hosts`, which keep whatever port Discord's voice gateway asked for.

## The panel (`launch/windows/panel*`)

- The panel follows the client named by a `watch` channel; an error from a window whose client has
  gone only closes that window's panel, and the next client gets a new one.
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
target it runs the Linux ones). Two fail there for what Wine 11 lacks: `a_notice_is_only_ever_text`
(`Windows.Data.Xml.Dom.XmlDocument`) and `a_process_tells_its_command_line`
(`ProcessCommandLineInformation`). CI runs clippy and the tests on Windows
itself, the two ignored `panel::` tests included; those need a desktop with WebView2:
`cargo test --locked -p vibecord 'panel::' -- --include-ignored`.
