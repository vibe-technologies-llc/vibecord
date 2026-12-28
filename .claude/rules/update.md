---
paths:
  - crates/vibecord-update/**
  - crates/vibecord-installer/**
  - crates/vibecord/src/update.rs
  - crates/vibecord/src/install.rs
  - crates/vibecord/src/windows/install.rs
  - crates/vibecord-control/src/update.rs
  - crates/vibecord-inject/src/hooks/update_watch.rs
  - .github/workflows/ci.yml
---

# Installing and updating

vibecord is built on the machine that runs it, with `-Ctarget-cpu=native`. `vibecord-update` holds
the whole of it (find, download, build, install); the installer, `vibecord update` and the
in-client updater are three callers.

## What "newest" is

The head of the newest `push` run of `ci.yml` on `main` that succeeded, asked of GitHub's API
without signing in (`release.rs`). `event=push` keeps out a fork's pull request from a branch called
`main`. So a push to `main` reaches every installed copy once CI passes, and renaming the workflow
file or the branch cuts the copies in use off from updates. GitHub allows 60 such lookups an hour per
network address, shared by everyone behind a VPN or a carrier's NAT; when they are used up the updater waits
until they reset (`RateLimited`).

A binary built this way carries its commit through `VIBECORD_COMMIT`, printed by `--version` as
`0.1.0+<commit>`. That is how `Updater::installed` knows what is installed. A copy without it
was built by hand (`cargo xtask install`).

## Building (`updater.rs`, `toolchain.rs`, `workspace.rs`)

- Everything sits in `<cache dir>/vibecord/build`: the source from codeload unpacked to one fixed
  path, so Cargo rebuilds only what changed, the target directory, `build.log`, and `ready.json`,
  which names a finished build that is not installed yet. `build.lock` keeps two builds apart.
- The system's Cargo is used when it is at least the version in the downloaded source's
  `crates/vibecord-update/oldest-cargo.txt`; otherwise rustup, checked against its published SHA-256,
  installs a private one in the same directory, away from `~/.cargo`. Raise that file when the code
  starts to need a newer compiler. A linker has to be there already, and its absence is reported
  before the build starts.
- `Pace::Background` runs Cargo at the lowest priority on half the threads. Dropping the `build` future
  stops Cargo.
- `Updater::install` runs `<new build> install`, so a version installs itself its own way.

## Going back

`history.json` beside `ready.json` (versioned, written through a `.tmp` sibling and a rename, `history.rs`)
holds the commit the last install `replaced` and the one `skipped`. `Updater::install` records the
replaced commit whichever caller installs, and `vibecord install` does too, since a version being
gone back to may predate the record. `vibecord update --back`, `vibecord-installer back` and the
window's **Go back** build the replaced commit (`build_back`), which marks the installed one as
skipped before anything is installed. The automatic check offers a skipped commit without building
it; installing that commit, or an explicit `vibecord update` that looks up the newest, lifts the
skip. A damaged record is started over; one with a newer format is left alone and reported. A build
from before this record existed knows nothing of the skip. `vibecord uninstall` removes the record
with the build directory.

When `vibecord update` cannot look up the newest version and a finished build differs from the
installed one, it installs that and says why the lookup failed, leaving the skip as it was.
`--check` names a waiting build.

## Updating from inside the client (`crates/vibecord/src/update.rs`)

`ClientUpdates` exists only when the running binary is the installed copy; otherwise the client
shows no update row. A minute after the launch and every six hours it looks for a newer version and
builds it in the background, when `[update] automatic` is on (the default) and the copy is stamped. A
copy built by hand is replaced only when the user asks. With `automatic` off nothing contacts
GitHub until **Check now**. A version that failed to build is not tried again on its own in that launch.

**A new version is installed only when Discord is closed**: after the client and its restarts have
exited, or at the start of the next launch if vibecord was killed first (it then starts the new
binary in its place). Phoenix can restart itself while vibecord runs, and would then preload the new
shim against the old proxy. `install_ready` does nothing when the installed copy is no longer
the running one, so a build the user installed by hand meanwhile stays; `vibecord install` drops a
waiting build for the same reason.

The stage goes to the client through the control socket (`control.md`). Its wording is shared by the
Linux page and the Windows panel (`vibecord-control/src/update.rs`). On Linux `update_watch.rs` asks
for `about` every half second while a stage is busy and for ten seconds after a click, and redraws the
page when it changed; both go through the hooks' control worker (`inject.md`).

## The installer (`vibecord-installer`)

One egui window over `vibecord-update`, plus `install [--commit <sha>]`, `back`, `check` and `uninstall`.
`state.rs` is the whole state machine, pure and tested; `worker.rs` runs the work on a background
runtime and answers with events; `gui.rs` only draws. egui rather than GPUI because it links no
system library. It installs even while Discord runs and then says to
restart it, since the person asking is there to do so.
On Windows, **Start Discord** asks before it passes `--temporary-trust`.

CI builds it for both systems on each push to `main` and keeps the binaries as artifacts of the run.

Seen in Phoenix 2.0.102204 (December 2026), against throwaway data and cache directories: the
automatic check, the build, the row following it without pointer movement, the switch landing in
`config.toml`, **Check now** and **Update now**, a close during a build leaving the installed copy
alone, and the finished build installed when Discord closed. With curl as the client: a waiting build
installed at the start of a launch. The private Rust path: a full install with no Cargo on `PATH`.
