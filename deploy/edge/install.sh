#!/bin/bash
# Single-purpose Ubuntu origin. Firewall and SSH must be configured first.
set -euo pipefail
export LC_ALL=C
cd "$(dirname "$0")"
if [[ $EUID != 0 || $# -lt 1 || $# -gt 2 || ( $# == 2 && $2 != --prepare && $2 != --reload ) ]]; then
    echo 'Usage as root: bash deploy/edge/install.sh HOSTNAME [--prepare|--reload]' >&2
    exit 2
fi
host=$1
site=/etc/nginx/conf.d/waillet.conf
default=/etc/nginx/sites-enabled/default
webroot=/var/www/waillet-acme
exec 8>/run/waillet-edge.lock
flock -n 8
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
python3 render.py "$host" http > "$work/http"
python3 render.py "$host" tls > "$work/tls"
ufw status | grep '^Status: active$' >/dev/null
grep -Eq '^IPV6=yes$' /etc/default/ufw
if [[ -e "$site" ]] && ! grep -Fq "server_name $host;" "$site"; then
    echo 'An existing Waillet site has a different hostname. Check the hostname before migration.' >&2
    exit 1
fi
publish() {
    local old_default=''
    if [[ -e "$site" ]]; then cp -p "$site" "$work/previous"; else rm -f "$work/previous"; fi
    if [[ -L "$default" && "$(readlink -f "$default")" == /etc/nginx/sites-available/default ]]; then
        old_default=$(readlink "$default")
        unlink "$default"
    fi
    install -m 644 "$1" "$site.new"
    mv -f "$site.new" "$site"
    if ! nginx -t || ! systemctl reload-or-restart nginx; then
        if [[ -e "$work/previous" ]]; then cp -p "$work/previous" "$site"; else rm -f "$site"; fi
        if [[ -n "$old_default" ]]; then ln -s "$old_default" "$default"; fi
        exit 1
    fi
}

if [[ ${2:-} == --reload ]]; then
    # Restrict route updates to a previously installed TLS site for this host.
    grep -Fq "ssl_certificate /etc/letsencrypt/live/$host/fullchain.pem;" "$site"
    publish "$work/tls"
    exit 0
fi

# Never downgrade a working TLS site when rerunning or waiting on DNS.
install -d -m 755 "$webroot/.well-known/acme-challenge"
if [[ ! -s "$site" ]]; then publish "$work/http"; fi
systemctl enable --now nginx
ufw allow 80/tcp comment 'Waillet ACME webroot'
if [[ $# == 2 ]]; then exit 0; fi
install -d -m 755 /etc/letsencrypt/renewal-hooks/deploy
install -m 755 reload-nginx.sh /etc/letsencrypt/renewal-hooks/deploy/waillet-nginx
certbot certonly --non-interactive --agree-tos --register-unsafely-without-email \
    --webroot -w "$webroot" --cert-name "$host" -d "$host" --keep-until-expiring
publish "$work/tls"
systemctl enable --now certbot.timer
while read -r net; do
    ufw allow proto tcp from "$net" to any port 443 comment 'Waillet Cloudflare'
done < cloudflare.txt
