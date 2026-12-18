#!/bin/bash
set -euo pipefail
cd /opt/waillet
test "$(id -u)" = 0
test -x deploy/activate
test -f deploy/release.py
test -f deploy/receiver.py
test -f deploy/isolation.py
test -f compose.credential.yaml
test -f server/agent.toml
if find . \( ! -user root -o -perm /022 -o -type l \) -print -quit | grep -q .; then
    echo "Install only root-owned files without symlinks or group/world write access." >&2
    exit 1
fi
install -d -m 0700 /etc/waillet /var/lib/waillet
id waillet-cd >/dev/null 2>&1 || useradd --system --user-group --no-create-home --shell /usr/sbin/nologin waillet-cd
test "$(id -Gn waillet-cd)" = waillet-cd
tmp=$(mktemp)
trap 'rm -f "$tmp"' EXIT
echo 'waillet-cd ALL=(root) NOPASSWD: /opt/waillet/deploy/activate ""' > "$tmp"
visudo -cf "$tmp"
install -m 0440 "$tmp" /etc/sudoers.d/waillet-deploy
install -m 0644 deploy/waillet-cd.service /etc/systemd/system/
systemctl daemon-reload
systemctl enable waillet-cd
systemctl restart waillet-cd
