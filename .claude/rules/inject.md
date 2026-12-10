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
name exactly which broke. The layer is on by default; `[inject] enabled = false` turns it off, and a launch without a client binary
skips it with a warning.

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

## What a real hook attaches to

The engine has inline-hooked functions inside the running client (Phoenix 2.0.101321) with the
client healthy and the hooks restored on exit, so the mechanism is not in question; what is open
is the targets (`docs/FEATURES.md`). `hooks::builtin()` holds only `mutex-probe`, a diagnostic
that counts `pthread_mutex_lock` calls to prove a hot hook runs; it is not a feature.

Two facts from the live runs steer the targets:

- **FreeType is cold.** The client exports and links FreeType (`FT_Get_Char_Index`,
  `FT_Load_Glyph`, `FT_Get_Advance`, `FT_Get_First_Char`) but calls none of them while rendering.
  GPUI shapes and rasterizes with Rust crates (`harfrust`, `read-fonts`, `swash`). Never target
  FreeType for render-path work.
- **Locking is futex-based.** `pthread_mutex_lock` is hit only during C-library init, because
  `parking_lot` and `std` locks use futex syscalls directly. Hot Rust paths are not reachable
  through libc pthread symbols.

So UI hooks attach to Phoenix's own GPUI render, paint and menu functions, located by pattern with
the `phoenix-hook-dev` skill; exported-symbol and libc routes serve only diagnostics. A hook on a
hot path uses `InlineHook::install_with`, which sets the trampoline before the patch goes live.
