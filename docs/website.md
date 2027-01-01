# The website and its deployment

`website/` is the public site at `https://vibecord.xyz`. `build.py` fills `index.template.html` with
the plugin list and count from the **Plugins** section of `README.md` and copies `static/` beside it,
so a plugin added to the README appears on the site at the next deployment.
Asset addresses carry a hash of the file, so a cache never pairs a new page with an old stylesheet.

```sh
python3 -I website/build.py <directory>
```

## Deploying

The site and the sync server share one host and one name. Caddy listens on port 80, sends `/v1/*` to
`vibecord-server` on `127.0.0.1:8471` and serves the site for everything else.

```sh
rustup target add x86_64-unknown-linux-musl
website/deploy/deploy.sh <user@host>
```

The script builds a static server binary and the site here, copies both over SSH, checks the Caddyfile
and restarts the two services. The host needs systemd, Caddy and a user who can run `sudo` without a
prompt. Running it again updates the host and leaves `/etc/vibecord-server` and the stored settings alone.

`vibecord-server` stays stopped until `/etc/vibecord-server/config.toml` and
`/etc/vibecord-server/discord-secret` exist ([sync-server.md](sync-server.md)), with
`public_url = "https://vibecord.xyz"`. The site works without it, and `/v1/*` answers `502`.

## Network

Port 80 is plain HTTP, so it must be reachable only from the proxy that terminates TLS. Visitors reach
Cloudflare, Cloudflare reaches the edge proxy, and the host's firewall accepts port 80 from the edge
proxy alone. Limiting visitors to Cloudflare's address ranges is the edge proxy's job, because the host
only ever sees the edge proxy's address.
