---
paths:
  - crates/vibecord-sync/**
  - crates/vibecord-server/**
  - crates/vibecord/src/sync.rs
  - crates/vibecord/src/settings_file.rs
  - docs/sync-server.md
---

# Settings sync

Plugin settings (`[plugins.*]` of `config.toml`) and the saved documents of plugins that opt in
(Message Tags' tags, Text Replace's rules, Edit Users' names) follow the user across machines
through `vibecord-server`, which the user runs on their own server. The account is the user's
Discord account, proven through Discord's OAuth2; the settings are encrypted on the machine with a
passphrase the server never sees. Deploying it is `docs/sync-server.md`.

## Crates

| Crate | Holds |
|---|---|
| `vibecord-sync` | What both sides share: the wire types and routes (`protocol.rs`), the envelope (`envelope.rs`), the three-way merge (`merge.rs`), base64url, randomness and SHA-256 on graviola (`encoding.rs`), and a small rustls-on-graviola HTTP/1.1 client (`https.rs`) |
| `vibecord-server` | A library (config, store, logins, Discord OAuth, routes, `serve`, `accept`) and a thin `main.rs`; the CLI's tests run the real server from it |
| `vibecord` | `sync.rs`: the profile, `Syncer`, the login flow, `ProfileReport`; `settings_file.rs` writes and removes the keys |

## Privacy and security

- **The server learns one thing about the person: their Discord user id.** OAuth asks only for
  `identify`, the server reads `id` from `users/@me` and revokes the access token at once; no
  name, avatar or e-mail is read or stored. Only ids in `allowed_users` get in.
- **End to end.** The CLI derives a 32-byte key from the passphrase with Argon2id (64 MiB, 3
  passes, 1 lane, 16-byte random salt) and seals the settings with XChaCha20-Poly1305 (24-byte
  random nonce). The associated data is `vibecord-sync/<format>/<user id>/<salt>`, so a copy
  cannot be moved to another account or paired with another salt. The server stores the envelope
  (`format`, the KDF parameters, nonce, ciphertext) and a revision, never plaintext. `open`
  refuses KDF parameters above 1 GiB, 16 passes or 16 lanes, so a hostile server cannot make a
  machine spend unbounded memory.
- **Rollback.** Sealed contents carry a `generation` that every push raises; a machine refuses
  (`Rollback`) settings older than the generation it last saw, so the server cannot replay an
  old copy. It cannot forge one either: only passphrase holders can seal.
- **Login** is a loopback redirect with PKCE (RFC 8252/7636). The CLI binds `127.0.0.1:<random>`,
  picks a random `state` and verifier, and opens `<server>/v1/login?port&state&challenge`. The
  server keeps the login under a random key (10 minutes, 256 at most), which goes to Discord as
  OAuth's `state`; the callback checks it, asks Discord who signed in, refuses ids outside
  `allowed_users`, and redirects to `http://127.0.0.1:<port>/callback` with a one-time code (2
  minutes) and the CLI's own `state`. `POST /v1/token` trades code and verifier for a device
  token; a code is gone after one try, right or wrong, so the code alone is worth nothing.
- **Device tokens** are 32 random bytes; the server stores their SHA-256 only (`tokens.json`),
  so its data directory does not hold usable credentials. `DELETE /v1/token` revokes one,
  `DELETE /v1/account` deletes the settings and every token of the account.
- **Transport.** The client speaks plain http only to loopback hosts (`is_loopback_host`) and
  https with webpki roots otherwise. The server refuses a `public_url` that is not https (loopback
  aside) and a non-loopback `listen` without `[tls]`, so it is either behind a TLS reverse proxy
  on loopback or serves TLS itself (rustls on graviola, the certificate and key as PEM). Every
  answer is `Cache-Control: no-store` and `Referrer-Policy: no-referrer`.
- **Files.** The server's data directory is 0700 and every file 0600, written through a
  `.partial` sibling and a rename. The CLI's profile `~/.local/share/vibecord/sync.json` is
  0600 and holds the server, user id, device token, the derived key (never the passphrase), the
  last synced snapshot, the time of the last finished sync, the last failure and the plugins left
  out; whoever reads it can read and change the synced settings, like the
  config file itself.

## Merge (`merge.rs`, `sync.rs`)

- A snapshot is `plugin id → key → JSON value`. `merge(base, local, remote)` keeps, per key,
  the remote value unless the local one changed since `base` (the snapshot both sides last
  agreed on), so a clash goes to this machine, and a removed key stays removed.
- The local side is the file's `[plugins]` tables plus every base entry this build cannot write
  (a plugin or setting it does not have, a value outside its spec): those are kept for the other
  machines instead of being read as deleted. Writing applies only what `applicable` accepts
  (validated by the plugin's specs, `enabled = false` never for a required plugin), one key at a
  time through `ConfigFileSettings`, so comments survive and the file stays valid; a key that
  went away is removed (an emptied table goes with it).
- **Saved documents** go whole. A plugin opts in with `Plugin::syncs_saved_state` (only for a
  document that is the user's own configuration; Message Logger's log of other people's messages
  never does). Contents carry `documents: plugin id → {written_at_ms, document}` (`#[serde(default)]`,
  so envelopes from before it open), `written_at_ms` being the file's modification time. The
  profile keeps `documents_base`, a SHA-256 of each document as last agreed. The remote copy is
  taken when it changed since that hash and the local one did not, or is newer; otherwise the
  local one is pushed. A deleted local document is not propagated.
- **A document is written only while no plugin holds it**: by the sync at launch (before
  `restore_all`), and by `sync login` and `sync now` when Discord is not running through
  vibecord (`vibecord_is_serving`). The 30-second watcher and the sync after Phoenix exits only
  push; a remote document they would take stays out of `documents_base`, so the next launch takes
  it.
- A push sends the merged snapshot with `if_revision`; the server answers 409 when another
  machine saved first, and the sync starts over from a fresh read, three times at most. What the
  failed attempt read becomes the base, never what it merged, so changes that were not sent still
  count as this machine's.

## Plugins left out

- `vibecord sync exclude <plugin>` and `include <plugin>` keep the list in `sync.json`, so it is
  per machine and never synced; both need a signed-in machine and a plugin id this build has.
  `logout` deletes the list with the profile; signing in again without it keeps the list.
- An excluded plugin is removed from the file, base and shared sides before the merge, so it is
  neither written here nor sent, and no absence on this machine reads as a deletion. Its entries
  and document in the shared copy are carried into every push as they were read. `exclude` drops
  its base and document hash.
- `include` marks the plugin `rejoining` until a sync finishes. It merges like one with no history,
  so keys and documents only one side has are kept, but where both sides have a key or document the
  shared one wins (unlike a first sync, where this machine wins). A document held because Discord
  is running keeps a hash of the local one as its base, so the shared one still wins later.
- A profile with an excluded or rejoining plugin is written as version 2, which an older build
  refuses instead of syncing what was left out; otherwise it stays version 1.
- A sync rereads the list when it saves the profile, so an `exclude` made while it was on the
  network is kept.

## Failures

A sync that ends in an error or times out records `last_failure` (reason and Unix time in ms) in
`sync.json`; the next finished sync clears it. The reason is the error chain, except that a refusal
keeps only its step and HTTP status (never the server's body), a config error only says to run
`vibecord plugins` (parse errors quote the file), and a decryption error keeps no source; the
token, key and user id are also replaced, and it is capped at 240 characters. `sync status` prints
it with the excluded plugins. `ProfileReport` reads the file each time `About` is asked for and
gives it as `AboutView::sync` (`control.md`); nothing else polls it.

## When it runs

- `vibecord sync login <server>` signs in, asks for the passphrase (an existing account's is
  checked by opening the stored copy; a new one needs 12 characters and a repeat), and syncs.
  On a first sync the union of both sides is kept, this machine winning clashes.
- `vibecord run` syncs before the plugins are built (5 s, failing open to the local settings),
  so pulled changes take effect in that launch. During the session a task checks every 30 s
  whether the file's plugin settings differ from the last synced snapshot and syncs when they
  do, and once more (5 s) after Phoenix exits. Changes another machine makes mid-session reach
  this one's file at its next sync but its running plugins only at the next launch.
- `vibecord sync now`, `status`, `exclude`, `include` and `logout [--forget]`. Without a profile nothing syncs and
  nothing is asked of any server.

## Not synced

`[inject]`, `[phoenix]`, `[surface]` (machine-specific) and the saved documents of plugins that
do not opt in (Message Logger's log and images, caches, notifier snapshots).
