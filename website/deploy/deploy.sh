#!/usr/bin/env bash
set -euo pipefail

target="${1:?usage: website/deploy/deploy.sh <user@host>}"
repository="$(cd "$(dirname "$0")/../.." && pwd)"
binary="$repository/target/x86_64-unknown-linux-musl/release/vibecord-server"
staging="$(mktemp -d)"
trap 'rm -rf "$staging"' EXIT

cd "$repository"
cargo build --locked --release -p vibecord-server --target x86_64-unknown-linux-musl
python3 -I website/build.py "$staging/site"
cp website/deploy/Caddyfile website/deploy/vibecord-server.service website/deploy/activate.sh "$binary" "$staging/"
chmod -R u=rwX,go=rX "$staging"

tar -C "$staging" -cz . | ssh "$target" 'sh -c "set -e; d=\$(mktemp -d); tar -xz -C \$d; sudo bash \$d/activate.sh; rm -rf \$d"'
