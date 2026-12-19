#!/usr/bin/env bash
set -euo pipefail

usage="usage: fetch-client.sh [stable|ptb|canary] [version, the channel's latest by default]"
channel="${1:-stable}"
version="${2:-}"
clients="${VIBECORD_CLIENTS:-${XDG_CACHE_HOME:-$HOME/.cache}/vibecord/clients}"

case "$channel" in
stable | ptb | canary) ;;
*)
	echo "$usage" >&2
	exit 2
	;;
esac

if [[ -z "$version" ]]; then
	feed="https://updates.discord.com/distributions/phoenix/manifests/latest"
	version="$(curl -fsS "$feed?channel=$channel&platform=linux&arch=x64" |
		python3 -I -c 'import json, sys; print(*json.load(sys.stdin)["full"]["host_version"], sep=".")')"
fi

[[ "$version" =~ ^[0-9]+(\.[0-9]+)*$ ]] || {
	echo "$usage" >&2
	exit 2
}

directory="$clients/$version"
client="$directory/discord-phoenix"

if [[ ! -f "$client" ]]; then
	mkdir -p "$directory"
	staging="$(mktemp -d "$directory/.fetch-XXXXXX")"
	trap 'rm -rf "$staging"' EXIT

	curl -fsS "https://$channel.dl2.discordapp.net/distro/phoenix/$channel/linux/x64/$version/full.distro" |
		brotli -d |
		tar -x -C "$staging" files/bin/discord-phoenix

	mv "$staging/files/bin/discord-phoenix" "$client"
fi

echo "$client"
