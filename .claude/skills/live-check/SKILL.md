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
version = 2
[phoenix]
executable = "$S/fake-phoenix/bin/curl"
args = ["-sS", "-v", "-o", "/dev/null", "https://discord.com/api/v9/gateway",
        "--next", "-sS", "-o", "/dev/null", "-w", "science=%{http_code}\\n", "-X", "POST",
        "-H", "content-type: application/json", "--data", "{}", "https://discord.com/api/v9/science"]
TOML
cargo build --workspace
XDG_CONFIG_HOME="$S/config" XDG_DATA_HOME="$S/data" ./target/debug/vibecord run 2>&1 | grep -E 'issuer:|science='
```

Expect `issuer: CN=vibecord local interception authority` for `discord.com` and `science=204` (No Track answered
locally). Hosts outside the surface keep their real issuer. The sandboxed XDG directories keep the user's real
authority key and config untouched.

To check what plugins change at launch, turn them on in the sandboxed config and add requests
with `--next`: with `[plugins.hide-quests] enabled = true`, `https://discord.com/api/v9/quests/@me`
comes back `200` with an empty `quests` list from vibecord; with `[plugins.original-images]
enabled = true`, `-v https://media.discordapp.net/attachments/1/2/x.png?width=10` shows vibecord's
issuer (the plugin's `intercept_hosts` reached the authority and the shim) and Discord's own
`404`. Set `[inject] enabled = false` there, since curl is not a client the hooks can attach to.

A real Phoenix run (`./target/debug/vibecord run`) needs the user to close Discord first; ask before doing it.
