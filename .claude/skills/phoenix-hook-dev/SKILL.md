---
name: phoenix-hook-dev
description: Use when authoring or repairing a concrete in-client hook for Discord Phoenix — adding a new entry to hooks::builtin() in vibecord-inject, or fixing one that a Phoenix update turned to NotFound/Ambiguous in `vibecord hooks`.
---

# Authoring a Phoenix hook

Every hook finds its target in the live code by the strings it uses, by what it does with its arguments, or by an
authored pattern (`.claude/rules/inject-updates.md`), so the work is: find the function, prove a unique way to find it, write a detour, and confirm it live. This is iterative and needs the running client; each
attempt may crash Phoenix, so expect to relaunch.

## 1. Find the function from an anchor

`vibecord-xref` indexes every RIP-relative operand and direct branch in the client and resolves
relocated pointers, so it answers the questions `objdump` cannot on a 220 MB stripped `.text`:

```sh
export VIBECORD_XREF_BINARY=~/.config/discord/phoenix-<version>/bin/discord-phoenix
./target/debug/vibecord-xref strings 'nav/settings/user/'
./target/debug/vibecord-xref string-refs 'src/nav/settings/user/host/sidebar.rs' --back 0x80
./target/debug/vibecord-xref string-refs DESKTOP_PHOENIX_DEV
./target/debug/vibecord-xref function 0x11c95b88 --disassemble
./target/debug/vibecord-xref callees 0xac9302a
./target/debug/vibecord-xref refs 0x188fa690
./target/debug/vibecord-xref words 0x17f3ee58 24
```

`strings`, `string-refs` and `refs` show the first 50 matches, 20 matches and 40 data references, end
with how many they left out, and take `--limit <n>`.

Panic locations name source files: `string-refs <path> --back 0x80` follows the file name into
the `Location` structs that point at it and on to the functions that use them. Translation keys
(`USER_SETTINGS_PROFILES`, `DESKTOP_PHOENIX_DEV`) sit next to their English default and name what
a function draws. Phoenix calls its own functions through GOT slots, so `refs <slot>` lists a
function's callers. Jump tables on an enum (`movzx eax, sil; lea rcx, [table]; movsxd ...`) map
values to arms.

## 2. Author and prove how it is found

Prefer, in this order: the function holding a string (`MainImage::functions_holding`), then what it does with its
arguments (`asm::first_call_of`) and fields, then a register-agnostic shape (`find_shaped`), and bytes only last. Name
each step with `.part("…")` so `vibecord hooks` says what a later build lost. Check it on every cached client with
`vibecord hooks --check <client>` (the `phoenix-update` skill fetches them). For the byte pattern, when one is needed:

Take 16–32 bytes from the function's prologue, replacing call/branch displacements and RIP-relative offsets with `?`
so the pattern survives minor codegen changes. Prove it resolves **uniquely** across the whole executable before
trusting it — a second match means the hook reports `Ambiguous` and disables itself. Check a
distinguishing byte or a nearby anchor reference at the located address inside `locate`.

## 3. Write the detour

Implement `Hook` in a module under `crates/vibecord-inject/src/hooks/`, add it to `builtin()`. A
search more than one hook or a detour needs is a kit in `hooks/kits.rs`; `requires()` names the
kits and earlier hooks the new one cannot work without, `locate` writes nothing global and hands
what `install` needs through `Found` (`inject.md`). In `install`, call
`InlineHook::install_with(target, detour, |trampoline| ...)` and store the trampoline in a static the detour calls
before the patch goes live. The detour must match the target's real calling convention and must call the original through the
trampoline, not the patched entry. Keep GPUI element construction behind the detour; never assume a struct layout
without confirming it.

## 4. Confirm live

With `[inject]` on (the default), build the workspace, close Discord, `vibecord run`, then `vibecord hooks` — the hook should
read `on`. If Phoenix crashes on boot the detour's ABI or a relocated prologue is wrong; narrow by shrinking the
detour to a pass-through that only calls the original. `VIBECORD_LOG=debug` surfaces the engine's install log.

On a Plasma Wayland session neither synthetic X events nor XTEST reach the client on the user's
desktop. Drive it on a private display instead: a headless KWin
(`dbus-run-session kwin_wayland --virtual --socket <name>` with `XDG_RUNTIME_DIR` set to a short
private directory, since a socket path over 108 bytes fails), a rootful
`Xwayland :77 -geometry 1600x1000 -ac` on that socket, and `vibecord run` with `DISPLAY=:77` and
no `WAYLAND_DISPLAY`. XTEST works there, so `xdotool mousemove/click` and
`import -window root` drive and capture it. Relaunch Phoenix on the user's display afterwards.

Driving it there:

- A click lands only after pointer motion: move near the target, then onto it, then
  `mousedown 1`/`mouseup 1` with short sleeps. A bare `xdotool click` is often dropped.
- Wheel events close the settings modal, so never scroll it. To reach the vibecord page, open
  settings with the gear in the user panel, click the settings search box and type `vibecord`:
  the vibecord row stays listed under "No search results" (xdotool may type `v'becord`; the row
  shows either way).
- Before every click check the window's title (`xdotool search --name Discord getwindowname`): the
  rail's tiles move as DM bubbles come and go, and a click that misses the test server can land on
  Home and open a DM.
- Links really open: put a directory first in `PATH` with `xdg-open`, `gio` and `open` scripts that only log their
  arguments before `vibecord run`, or a click starts the user's browser.
- Shift and Ctrl do nothing through `xdotool` (`xdotool key ctrl+v` types a plain `v`); attach files with the composer's right-click menu, **Paste**.
- Text with shifted characters goes in through the clipboard: `xclip -selection clipboard -i <file>`,
  right-click the message box, **Paste**. Capture the box before pressing Return.
- Find the test server's rail tile by image match on a rail-only capture at every launch and click
  only on an exact match: an unread DM pushes the tiles down between two launches.
- A webhook made in the test server's channel settings posts, edits and deletes as someone other
  than the user, for checks that need another author. Keep its URL out of the output and delete it.
- The invite dialog lists the user's friends: never capture it, read the channel's Invites page.
- Frames lag on this display, by several seconds after a click; wait before `import`, and
  capture again when the modal looks half-faded. Never judge when something redrew from
  screenshots here: a page that re-rendered within milliseconds still shows its old state for
  seconds. Time it with temporary `eprintln!` markers carrying `SystemTime::now()` in the
  detour and the handler, read from the run log, and compare against a control build.
- Phoenix's stderr goes to the `vibecord run` log, but `vibecord-inject`'s `tracing` has no
  subscriber inside Phoenix. To bisect a detour that crashes, add temporary `eprintln!` markers
  and read them from the run log; `RUST_BACKTRACE=1` prints no frames for the stripped binary.
- Record the PIDs of the KWin and Xwayland you start and stop those PIDs only: `pkill -x
  Xwayland` also kills the desktop's own Xwayland.
- To attach files without a file dialog, put them on the display's clipboard as a file
  manager does and paste into the message box: `xclip -selection clipboard -t
  x-special/gnome-copied-files` with `copy` and one `file://` URI per line (keep its PID and
  stop it after). A `text/uri-list` alone pastes nothing.
- The client opens its window at 1600x2400 whatever the display, so a menu near the bottom
  runs off screen: start Xwayland taller (`-geometry 1600x1800`) and
  `xdotool windowsize <wid> 1600 1800` once it is up.
- To see which code runs on a click, attach gdb to the client (it needs
  `kernel.yama.ptrace_scope` at 0, which the user sets with `sudo sysctl`): `gdb -q -batch -p
  <pid> -x <script>` with `handle all nostop noprint pass`, breakpoints at `base + address`
  (base from the first `discord-phoenix` line of `/proc/<pid>/maps`), and a Python block that
  walks `gdb.newest_frame().older()` printing `pc - base`, then `detach`. Make the script
  detach itself on its breakpoint (trigger it if need be); never kill a gdb that still has
  breakpoints in the client, nor `pkill -f` a pattern your own shell's command line matches.

## Guardrails

- One pattern, one function, proven unique. Prefer a shorter wildcarded pattern anchored on a rare opcode sequence.
- Never hardcode an address or a struct offset; derive everything from a scan or a confirmed layout probe.
- A broken hook must fail to `NotFound`/`VerifyFailed`, never crash the client — keep `locate` strict.
