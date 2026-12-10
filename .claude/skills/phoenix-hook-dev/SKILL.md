---
name: phoenix-hook-dev
description: Use when authoring or repairing a concrete in-client hook for Discord Phoenix — adding a new entry to hooks::builtin() in vibecord-inject, or fixing one that a Phoenix update turned to NotFound/Ambiguous in `vibecord hooks`.
---

# Authoring a Phoenix hook

Every hook finds its target by scanning for an authored byte pattern, so the work is: find the function, prove a
unique pattern for it, write a detour, and confirm it live. This is iterative and needs the running client; each
attempt may crash Phoenix, so expect to relaunch.

## 1. Find the function from an anchor

Phoenix's panic/log machinery bakes source-file paths into rodata, which name what nearby code does. List them:

```sh
strings -n 8 -t x <client-binary> | grep -E 'discord-desktop[a-z-]*/src/.*\.rs' | sort -u
```

Pick an anchor close to the feature (e.g. `.../chat/context_menu.rs`). Find a function that references it by
disassembling and searching for a `lea reg, [rip+disp]` whose target is the string's virtual address, then walk back
to the enclosing function's first instruction (usually `f3 0f 1e fa` endbr64, or `55 48 89 e5`). `objdump -d
--start-address=/--stop-address=` over a window around the reference keeps the output small on this ~220 MB .text.

## 2. Author and prove the pattern

Take 16–32 bytes from the function's prologue, replacing call/branch displacements and RIP-relative offsets with `?`
so the pattern survives minor codegen changes. Prove it resolves **uniquely** across the whole executable before
trusting it — a second match means the hook reports `Ambiguous` and disables itself. Add a `verify` that re-checks a
distinguishing byte or a nearby anchor reference at the located address.

## 3. Write the detour

Implement `Hook` in a module under `crates/vibecord-inject/src/hooks/`, add it to `builtin()`. In `install`, call
`InlineHook::install(target, your_detour as *const ())` and store the returned `original()` trampoline in a static the
detour calls. The detour must match the target's real calling convention and must call the original through the
trampoline, not the patched entry. Keep GPUI element construction behind the detour; never assume a struct layout
without confirming it.

## 4. Confirm live

With `[inject]` on (the default), build the workspace, close Discord, `vibecord run`, then `vibecord hooks` — the hook should
read `on`. If Phoenix crashes on boot the detour's ABI or a relocated prologue is wrong; narrow by shrinking the
detour to a pass-through that only calls the original. `VIBECORD_LOG=debug` surfaces the engine's install log.

## Guardrails

- One pattern, one function, proven unique. Prefer a shorter wildcarded pattern anchored on a rare opcode sequence.
- Never hardcode an address or a struct offset; derive everything from a scan or a confirmed layout probe.
- A broken hook must fail to `NotFound`/`VerifyFailed`, never crash the client — keep `locate`/`verify` strict.
