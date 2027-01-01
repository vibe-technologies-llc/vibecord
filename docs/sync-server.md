# Running vibecord-server

`vibecord-server` keeps vibecord's plugin settings for the Discord accounts you allow, so every
machine you run vibecord on shares them. The settings are encrypted on each machine with a
passphrase the server never sees; the server stores ciphertext, the Discord user ids it allows,
and hashes of device tokens. How it works is in `.claude/rules/sync.md`.

The deployment commands here target Linux. On Windows, files inherit access permissions
from their parent directory. Use a private directory accessible only to the server account
for the client secret and server data.

`website/deploy/deploy.sh` does sections 2 and 3, except for the configuration and the secret, together
with the website ([website.md](website.md)).

## 1. A Discord application

In the Discord Developer Portal create an application (any name), open **OAuth2**, and:

- add the redirect `https://<your host>/v1/oauth/callback`, exactly;
- copy the **Client ID**;
- reset and copy the **Client Secret**, and write it alone into a file only the server's user can
  read: `install -m 600 /dev/stdin /etc/vibecord-server/discord-secret`.

Only the `identify` scope is asked for. Nothing is ever posted as the application.

## 2. Build and configure

```sh
cargo build --release -p vibecord-server
install -m 755 target/release/vibecord-server /usr/local/bin/
```

`/etc/vibecord-server/config.toml`:

```toml
listen = "127.0.0.1:8471"
public_url = "https://sync.example.org"
data_dir = "/var/lib/vibecord-server"
allowed_users = ["<your Discord user id>"]

[discord]
client_id = "<client id>"
client_secret_file = "/etc/vibecord-server/discord-secret"
```

Your user id is in Discord under **Settings ▸ Advanced ▸ Developer Mode**, then **Copy User ID**
on yourself. Unknown keys are refused, so typos show at start.

TLS: either keep `listen` on loopback behind a reverse proxy that terminates TLS for
`public_url` (Caddy: `sync.example.org { reverse_proxy 127.0.0.1:8471 }`), or let the server do
it with

```toml
listen = "0.0.0.0:443"

[tls]
certificate = "/etc/vibecord-server/fullchain.pem"
private_key = "/etc/vibecord-server/privkey.pem"
```

A `listen` reachable from other machines without `[tls]` is refused, and so is a `public_url`
that is not https.

## 3. Run it

A systemd unit, `/etc/systemd/system/vibecord-server.service`:

```ini
[Unit]
Description=vibecord settings sync
After=network-online.target

[Service]
ExecStart=/usr/local/bin/vibecord-server --config /etc/vibecord-server/config.toml
DynamicUser=yes
StateDirectory=vibecord-server
LoadCredential=discord-secret:/etc/vibecord-server/discord-secret
ProtectSystem=strict
ProtectHome=yes
PrivateTmp=yes
NoNewPrivileges=yes

[Install]
WantedBy=multi-user.target
```

With `DynamicUser` and `LoadCredential`, set `client_secret_file =
"/run/credentials/vibecord-server.service/discord-secret"` and `data_dir =
"/var/lib/vibecord-server"`. `VIBECORD_SERVER_LOG` takes an `EnvFilter` (default `info`); the
log never carries tokens, codes or settings.

## 4. Sign in from each machine

```sh
vibecord sync login https://sync.example.org
```

The browser opens Discord's consent page; after it, the terminal asks for the sync passphrase
(the first machine chooses it) and for a name for this device, which may stay empty. From then on `vibecord run` syncs at launch and after every
settings change. `vibecord sync status`, `vibecord sync now`, `vibecord sync logout` and
`vibecord sync logout --forget` (deletes the stored settings and every machine's sign-in) do the
rest. A forgotten passphrase cannot be recovered: `logout --forget` and sign in again with a new
one.

`vibecord sync devices` lists the machines signed in and `vibecord sync devices revoke <id>` signs
one out. `vibecord sync passphrase` changes the passphrase; every other machine then stops syncing,
with nothing on it lost, until `vibecord sync passphrase --enter` is run there. For a lost machine
do both: signing it out stops it from writing, and the new passphrase keeps later settings from
anyone holding its key.

## Backups

`data_dir` holds `accounts/<user id>.json` (the encrypted settings) and `tokens.json`. A backup
is a copy of the directory; restoring an older copy makes machines that saw newer settings
refuse it as a rollback until they sign in again. A copy from before a passphrase change opens with
the passphrase of that time.
