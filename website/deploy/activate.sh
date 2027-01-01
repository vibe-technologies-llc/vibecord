#!/usr/bin/env bash
set -euo pipefail

cd "$(dirname "$0")"

caddy validate --config Caddyfile --adapter caddyfile
install -d -m 755 /var/www
rm -rf /var/www/vibecord.new
cp -r --no-preserve=ownership site /var/www/vibecord.new
rm -rf /var/www/vibecord
mv /var/www/vibecord.new /var/www/vibecord
install -m 644 Caddyfile /etc/caddy/Caddyfile
install -m 755 vibecord-server /usr/local/bin/vibecord-server.new
mv /usr/local/bin/vibecord-server.new /usr/local/bin/vibecord-server
install -m 644 vibecord-server.service /etc/systemd/system/vibecord-server.service
install -d -m 755 /etc/vibecord-server

systemctl daemon-reload
systemctl enable caddy vibecord-server
systemctl restart caddy vibecord-server
systemctl is-active caddy
