---
name: live-check
description: Use to verify the real launch path (launcher, preload shim, trust bundle, proxy, plugins) end to end without closing or restarting the user's running Discord.
---

# Live check without touching Discord

`vibecord run` refuses while Phoenix runs, and restarting the user's client is disruptive. Instead, run a copy of
`curl` as a fake Phoenix install in a sandboxed XDG tree. curl resolves through libc and honours `SSL_CERT_FILE`, just
like Phoenix.

```sh
S=$(mktemp -d)
mkdir -p "$S/fake-phoenix/bin" "$S/config/vibecord" "$S/data"
cp /usr/bin/curl "$S/fake-phoenix/bin/curl"
cat > "$S/config/vibecord/config.toml" <<TOML
version = 1
[phoenix]
executable = "$S/fake-phoenix/bin/curl"
args = ["-sS", "-v", "-o", "/dev/null", "https://discord.com/api/v9/gateway",
        "--next", "-sS", "-o", "/dev/null", "-w", "science=%{http_code}\\n", "-X", "POST",
        "-H", "content-type: application/json", "--data", "{}", "https://discord.com/api/v9/science"]
TOML
cargo build --workspace
XDG_CONFIG_HOME="$S/config" XDG_DATA_HOME="$S/data" ./target/debug/vibecord run 2>&1 | grep -E 'issuer:|science='
```

Expect `issuer: CN=vibecord local interception authority` for `discord.com` and `science=204` (NoTrack answered
locally). Hosts outside the surface keep their real issuer. The sandboxed XDG directories keep the user's real
authority key and config untouched.

A real Phoenix run (`./target/debug/vibecord run`) needs the user to close Discord first; ask before doing it.
