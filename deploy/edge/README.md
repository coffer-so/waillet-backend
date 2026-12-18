# Waillet origin on Ubuntu

Run as root on the single-purpose server with nginx, certbot, python3 and UFW installed. Enable IPv6 filtering, allow SSH and set default inbound deny before starting. The installer removes only the stock Nginx default-site symlink. It preserves any working Waillet TLS site during repeat runs. Install these files in a root-owned directory.

1. Choose one lowercase hostname. Point its A record at the server. Remove any stale AAAA record. Enable the Cloudflare proxy before testing the public wallet.
2. Run the first command below if DNS is pending. It enables only the [HTTP-01 challenge](https://letsencrypt.org/docs/challenge-types/#http-01-challenge) over port 80. Keep the challenge path free from redirects, caching, access rules or bot challenges, especially before a trusted origin certificate exists.
3. Once DNS resolves, run the second command. [Certbot webroot](https://eff-certbot.readthedocs.io/en/stable/using.html#webroot) issues a certificate without stopping Nginx. The installer registers without an email address, enables the renewal timer and installs a reload hook. Monitor expiry separately.
4. Set Cloudflare SSL/TLS mode to [Full (strict)](https://developers.cloudflare.com/ssl/origin-configuration/ssl-modes/full-strict/), enable HTTPS at the edge for clients and bypass cache on this hostname. Preserve the HTTP challenge exception. Leave request bodies, headers and URL queries out of proxy and edge diagnostics.

```sh
host=waillet-be.coffer.so
bash deploy/edge/install.sh "$host" --prepare
bash deploy/edge/install.sh "$host"
nginx -t
systemctl is-active nginx certbot.timer
certbot renew --cert-name "$host" --dry-run
curl --fail --resolve "$host:443:127.0.0.1" "https://$host/ready" -o /dev/null -w '%{http_code}\n'
curl --fail "https://$host/ready" -o /dev/null -w '%{http_code}\n'
```

Both readiness probes should return 204. Port 443 admits the [Cloudflare origin ranges](https://developers.cloudflare.com/fundamentals/concepts/cloudflare-ip-addresses/) and local probes. Port 80 serves the ACME challenge path only. The API listens on loopback port 8787, the deployment receiver on loopback port 9714. Its POST route requires its own GitHub OIDC authorization. Metrics remain private. Nginx replaces forwarding headers with a single X-Real-IP. The wallet should trust only the exact address through which Nginx reaches the API container.

Cloudflare shares its source ranges across customers. The allowlist cannot authenticate a specific zone. Consider a zone-specific client certificate for authenticated origin pulls. Review [IPv4](https://www.cloudflare.com/ips-v4) and [IPv6](https://www.cloudflare.com/ips-v6) against `cloudflare.txt` when Cloudflare changes the list. Update that file, rerun the installer, then remove retired Waillet rules from UFW after checking ownership. The installer never resets the firewall.

## Wallet chat compatibility

Only for POST /v1/chat, an exact Chrome extension origin selects a fixed `X-Waillet-Client: chrome` presentation hint. Nginx discards any client-supplied hint and omits the extension ID. The hint cannot authenticate a wallet or change quota. It keeps unversioned EVM plans away from the legacy Solana decoder. See [the wallet guide](../../docs/WALLET_UI.md#extension-integration) for v1.

## Public Coffer FAQ

Only `POST /v1/coffer/faq` and its `OPTIONS` preflight reach the FAQ handler. Nginx strips credentials, replaces the client IP and forwards the browser's origin and preflight fields. Rust checks the origin and enforces 5 seconds between requests per IP, 60 per IP per rolling hour and 50 overall per rolling minute. The FAQ alone accepts 8,192-byte JSON bodies and up to 600 Unicode characters. It exposes the remaining wait in `Retry-After` to allowed origins on 429. Edge flood control returns 503. Separate edge flood controls protect this route without consuming wallet API capacity.

After updating the reviewed files on an existing HTTPS host, run the following from `/opt/waillet` as root. The command renders the TLS configuration, tests it and reloads Nginx. It restores the previous configuration on validation or reload failure. It does not request certificates or change firewall rules.

```sh
bash deploy/edge/install.sh waillet-be.coffer.so --reload
curl -i -X OPTIONS https://waillet-be.coffer.so/v1/coffer/faq \
  -H 'Origin: https://coffer.so' -H 'Access-Control-Request-Method: POST' \
  -H 'Access-Control-Request-Headers: content-type'
```

For offline tests use `NGINX_BIN=/usr/sbin/nginx python3 tests/edge.py` as an ordinary user. These tests use private temporary directories, ephemeral loopback ports and a test certificate.
