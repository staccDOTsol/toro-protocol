#!/bin/sh
# Installs or updates the server keeper. Run as root in the folder that holds the bundled cli.js,
# toro-keeper.service and toro-keeper-status (npm run bundle puts them into dist/server).
# The signing key is made on this machine by the service's own user and never shown; only its address is.
set -eu
cd "$(dirname "$0")"
[ "$(id -u)" = 0 ] || { echo "run as root" >&2; exit 1; }
/usr/local/bin/node -e 'process.exit(Number(process.versions.node.split(".")[0]) >= 20 ? 0 : 1)' || { echo "needs node 20 or newer in /usr/local/bin" >&2; exit 1; }

id toro-keeper >/dev/null 2>&1 || useradd --system --user-group --home-dir /var/lib/toro-keeper --no-create-home --shell /usr/sbin/nologin toro-keeper
install -d -o root -g root -m 0755 /opt/toro-keeper
install -d -o toro-keeper -g toro-keeper -m 0750 /var/lib/toro-keeper
install -o root -g root -m 0644 cli.js /opt/toro-keeper/cli.js
echo '{"type":"module"}' > /opt/toro-keeper/package.json
chmod 0644 /opt/toro-keeper/package.json
install -o root -g root -m 0755 toro-keeper-status /usr/local/bin/toro-keeper-status
install -o root -g root -m 0644 toro-keeper.service /etc/systemd/system/toro-keeper.service
[ -e /etc/toro-keeper.env ] || install -o root -g root -m 0600 /dev/null /etc/toro-keeper.env

if [ ! -e /var/lib/toro-keeper/keeper.json ]; then
  echo "new keeper address: $(runuser -u toro-keeper -- /usr/local/bin/node /opt/toro-keeper/cli.js keygen --keypair /var/lib/toro-keeper/keeper.json)"
fi
systemctl daemon-reload
echo "installed; start it with: systemctl enable --now toro-keeper"
