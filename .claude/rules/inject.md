---
paths:
  - crates/vibecord-inject/**
  - crates/vibecord-shim/src/boot.rs
---

# In-client injection

The network layer (proxy + plugins) covers everything on the wire. Inline UI integration — entries in Discord's own
context menus and settings, message decorations, theming through its design tokens — needs code running inside
Phoenix. That is `vibecord-inject`: an x86-64 inline-hook engine the shim loads into the client process.

## Why it survives updates

Phoenix is a stripped release binary with no stable symbols or ABI, so nothing may depend on a fixed address, offset
or struct layout. Every hook is a data-defined `Hook` whose `locate` **scans the live code for an authored byte
pattern** (`scan::Pattern`, `?` wildcards) rather than trusting an address. At startup the engine resolves each hook,
and a hook whose pattern no longer matches uniquely resolves to `NotFound`/`Ambiguous`, `verify` can reject a wrong
site, installation is wrapped in `catch_unwind`, and the outcome of every hook is written to `inject-status.json`.
A Phoenix update therefore disables the hooks it broke and leaves the rest — and `vibecord doctor` / `vibecord hooks`
name exactly which broke. The whole layer is off by default (`[inject] enabled = false`).

## Engine pieces

- `scan.rs`: `Pattern` (two-hex-digit bytes or `?`), `find_unique` (reports ambiguity), `find_all`.
- `image.rs`: `MainImage::current` reads `/proc/self/maps`, keeps the running executable's `r-xp` ranges, and
  `locate` scans them, treating a pattern found in two places as ambiguous.
- `hook.rs`: `Trampoline::build` steals ≥14 bytes of prologue, relocates them with `iced-x86`'s `BlockEncoder` (so
  RIP-relative operands and branches stay correct) and appends a **direct** jump back to the resumption point; the
  direct back-edge and a trampoline allocated within ±2 GB (`patch::reserve_near`) are what keep CET's indirect-branch
  tracking from faulting. `InlineHook::install` patches the target (5-byte rel jump when the detour is near, 14-byte
  indirect when far) and restores it on drop.
- `registry.rs`: runs every `Hook` with panic isolation and records a `HookReport`.
- `status.rs`: the JSON report the launcher clears before launch and the client writes; `doctor`/`hooks` read it.

## Loading contract

The shim's `boot.rs` registers an `.init_array` constructor that calls `vibecord_inject::init()` only when
`/proc/self/exe` equals `VIBECORD_INJECT_CLIENT` (the resolved main client binary), so Phoenix's helper processes,
which inherit `LD_PRELOAD`, never inject. `init()` is a no-op unless `VIBECORD_INJECT_STATUS` is set. The launcher
sets both only when `[inject]` is enabled and a client binary was found.

## Status

The engine is complete, tested (including a live self-hook in the test process), and **proven live**: it has inline-
hooked functions inside the running Phoenix client (both an exported symbol in the main image and `pthread_mutex_lock`
in libc), the client booted, logged in and rendered its real UI with the patches in place, the detour executed, and
the hooks restored on exit. `vibecord hooks` reported them installed.

`hooks::builtin()` currently holds only `mutex-probe`, a diagnostic that counts `pthread_mutex_lock` to confirm a hot
hook runs. It is not a feature; replace it with real hooks.

Findings from the live runs (Phoenix 2.0.101321), both of which steer where real hooks attach:

- **FreeType is cold.** The client exports and links FreeType (`FT_Get_Char_Index`, `FT_Load_Glyph`,
  `FT_Get_Advance`, `FT_Get_First_Char`) but calls none of them while rendering — all four counters stayed at 0 while
  the real UI drew. GPUI shapes and rasterizes with Rust crates (`harfrust`, `read-fonts`, `swash`). Do not target
  FreeType for render-path work.
- **Locking is futex-based.** `pthread_mutex_lock` is hit only a handful of times (C-library init), because the Rust
  sync primitives (`parking_lot`, `std`) use futex syscalls directly. Hot Rust paths are not reachable through libc
  pthread symbols.

So the real UI hooks must attach to Phoenix's own GPUI render/paint/menu functions, located by pattern
(`phoenix-hook-dev`). The exported-symbol and libc routes only serve diagnostics.
