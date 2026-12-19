---
name: phoenix-update
description: Use when a new Discord Phoenix build stops working with vibecord (client offline, TLS errors, plugins inert, gateway relayed without plugins) or when checking a fresh Phoenix release for compatibility.
---

# Responding to a Phoenix update

## Before or after it arrives: the in-client hooks

```sh
F=.claude/skills/phoenix-update/scripts/fetch-client.sh
for channel in stable ptb canary; do
  ./target/debug/vibecord hooks --check "$($F $channel)" | grep -A4 '^\[off\|missing\|hooks installed'
done
```

`fetch-client.sh <channel> [version]` downloads a build's client into `~/.cache/vibecord/clients/<version>/`, and
`hooks --check` tries every hook on it without starting it, naming the parts each missing hook lacks. Canary is a few
days ahead of stable, so a break found there is fixed before users see it. Keep the older clients:

1. Save `hooks --check` of every cached client before changing a hook (the `hooked at 0x…` lines).
2. Repair the hook by what it names or does (`.claude/rules/inject-updates.md`), never by re-recording bytes alone.
3. Check again on every client. The older builds must give the same addresses as before: a count of
   "all installed" does not show a hook that moved to the wrong function, and that crashes the client.
4. Exercise each repaired hook live (`phoenix-hook-dev`, step 4), clicking what it draws.

## The launch and the wire


1. Build and run the probes: `cargo build --workspace && ./target/debug/vibecord doctor`. Each `FAIL`/`warn` names
   the assumption that broke:
   - `install`: layout changed. Inspect `~/.config/discord/phoenix-*/` and `discord-packaging.json`; adapt
     `crates/vibecord/src/phoenix.rs`.
   - `preload` or `dns`: the shim cannot redirect any more. Check `nm -D --undefined-only <binary> | grep -E 'getaddrinfo|connect'`
     and whether a resolver crate appeared. This needs a new interception approach, not a constant tweak.
   - `trust`: the client may pin roots or stopped reading `SSL_CERT_FILE`.
   - `gateway`: a new compression name. Add it to `DEFAULT_COMPRESSIONS` in `vibecord-surface` (users can bridge it
     immediately with `[surface.gateway_compressions]`) and, if the framing differs, a codec in `codec.rs`.
2. Read the endpoints the new build uses:
   `grep '"endpoints"' ~/.config/discord/phoenix/logs/libdiscord.log | tail -1`. New hosts go into the surface defaults.
3. For anything else, mine the binary: `strings -n 6 <binary> > /tmp/s.txt`, then look for crate paths
   (`ld_desktop_crates__<crate>-<version>`), gateway strings (`encoding=`, `compress`, `-stream`) and env names
   (`LIBDISCORD_`, `SSL_CERT`, `PROXY`). Strings are concatenated without separators, so grep for substrings.
4. Encode every new fact as a surface default plus a doctor probe, update `.claude/rules/surface.md`, and verify with
   the `live-check` skill.
