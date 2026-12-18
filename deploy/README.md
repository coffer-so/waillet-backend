# Production operations

Use a dedicated x86-64 Ubuntu 26.04 host with Docker Engine, Compose v2.40 or newer, Nginx, Certbot, UFW, Python 3, PyJWT, cryptography, Gunicorn 25.1+ and sudo. The release host needs no GitHub token, Git checkout or Rust compiler. See [the wallet guide](../README.md) for local launch and [inference rates](INFERENCE.md) for model selection.

## Presentation limits

Set `WAILLET_DEMO_LIMITS=1` in the root-owned `/etc/waillet/.env` and recreate the API via the release procedure to allow one turn per verified signer every two seconds. Each API process admits up to four concurrent turns, 80 per minute and 4,000 per rolling day. Guests can use two slots, 60 turns per minute and 3,000 per rolling day within those totals. Restore `0` for two turns per rolling minute. Confirm the selected value on the running API. The [wallet limits](../SPEC.md#throttling) retain concurrency and per-day caps. The [public FAQ](../SPEC.md#faq-limits-and-failures) always uses its independent 5-second, 60/hour per-IP and 50/minute global limits.

## First install

1. Configure a non-password SSH login and verify it in a second session. Allow that SSH port in UFW with IPv6 filtering, deny other incoming traffic by default, then enable the firewall. Install security updates. On a 1 GB host provide swap. Keep the application and receiver on loopback.
2. Transfer the reviewed files from a trusted checkout to the root-owned directory shown below. Never transfer an entire working tree. Set TARGET to the SSH destination already verified for this server. Use your existing SSH config for its identity file.

~~~sh
ssh "$TARGET" 'install -d -m 755 /opt/waillet'
COPYFILE_DISABLE=1 tar --exclude=__pycache__ -czf - compose.yaml compose.credential.yaml \
  server/agent.toml server/knowledge/COFFER-LICENSE deploy |
  ssh "$TARGET" 'cd /opt/waillet && tar --no-same-owner -xzf - && chmod -R go-w .'
~~~

3. On the host, as root, run the following for the initial install. Before enabling the receiver, confirm the hardcoded private repository, main ref, workflow file and hostname. Follow the [origin guide](edge/README.md) for Cloudflare, HTTP-01 and certificate renewal. Verify that the 172.30.58.0/28 subnet does not overlap another network.

~~~sh
apt-get update
apt-get install docker.io docker-compose-v2 docker-buildx nginx certbot ufw \
  fail2ban unattended-upgrades python3-jwt python3-cryptography gunicorn sudo
systemctl enable --now docker fail2ban
docker pull postgres:16-alpine@sha256:e7642ac3e515e24afb33f63eb6a21f3326e4c0ae6110129f5ef206ee48502c93
docker pull debian:bookworm-slim@sha256:e67eeead736ff7bbe258ef088bff683635c561b1fcfefad0806c1df4ab49ce0e
cd /opt/waillet
install -d -m 700 /etc/waillet
test -e /etc/waillet/.env || install -m 600 deploy/.env.example /etc/waillet/.env
vi -n /etc/waillet/.env
./deploy/install.sh
bash deploy/edge/install.sh waillet-be.coffer.so
~~~

4. Enable GitHub Actions on the private repository. Push to main or dispatch **Waillet CI and deploy** on main. The first signed deployment initializes PostgreSQL. For migration, start only the database first and restore a verified backup before starting the API. Never run two Telegram pollers for one bot.
5. Check readiness and run the authenticated smoke probe below. A fresh API process requires clients to sign a new login. Chat history survives until expiry or reset. A deployment briefly interrupts requests.

## Configuration and rotation

Edit only the root-owned file at /etc/waillet/.env with mode 0600. The parser accepts literal unquoted assignments, blank lines and lines beginning with #. The [example](.env.example) contains every accepted setting. Select one provider and one active model for it. Keep the private Telegram user ID positive. The limit is a service-wide daily token budget, independent of provider billing. Rotating a key also requires revoking the old credential at its issuer.

~~~sh
cd /opt/waillet
vi -n /etc/waillet/.env
python3 -I deploy/release.py apply
python3 -c 'import json; d=json.load(open("/var/lib/waillet/current.json"))["env"]; print(d["WAILLET_PROVIDER"],d["WAILLET_MODEL"])'
docker exec waillet-api-1 waillet-smoke
~~~

Use a separate GetBlock HTTPS URL for each network. The host accepts `https://shared.<region>.getblock.io/<access-token>` with an optional trailing slash and a maximum length of 2,047 bytes. Keep all URLs in `/etc/waillet/.env`. Do not copy them into the checkout, a Compose environment, command arguments or logs.

| Host setting | Verification | When omitted |
| --- | --- | --- |
| `CWALLET_RPC_URL` | Solana mainnet genesis hash and batch reads | `https://api.mainnet-beta.solana.com` |
| `CWALLET_AVALANCHE_RPC_URL` | C-Chain ID 43114 and batch reads | `https://api.avax.network/ext/bc/C/rpc` |
| `CWALLET_ETHEREUM_RPC_URL` | Ethereum chain ID 1, reserved on the host | Unset |

Verify the network and batch support before rotation. Startup checks URL syntax offline. After activation, query a real public address on each active chain. The smoke probe uses the zero EVM address, so it skips RPC. A failed private endpoint does not switch to a public endpoint.

The API receives its active provider key, `solana_rpc` and `avalanche_rpc` as separate read-only 0400 mounts from a root-only directory. `CWALLET_RPC_URL_FILE` and `CWALLET_AVALANCHE_RPC_URL_FILE` contain only paths under `/run/secrets`. The Ethereum URL stays on the host. The bot receives only its own two credentials. Docker administrators are trusted. Never dump a live environment or full container inspection into tickets or logs.

### First upgrade from a release without RPC mounts

Pause deployments during the change. Preserve the old helper, overlay and environment in protected storage. Before replacing `deploy/production.yaml`, locate the previous release’s `env.WAILLET_SECRETS` directory in `/var/lib/waillet/current.json`. In that directory create only missing `solana_rpc` and `avalanche_rpc` files, each containing its previous public default URL from the table and a final newline. Set owner `10001:10001` and mode `0400`. Never overwrite an existing credential. This lets the new overlay restart the old image on a failed activation.

Install the reviewed host files together and deploy the matching API binary. Keep the prior mounts intact until activation succeeds. On a full infrastructure rollback restore the matching helper, overlay and environment together. The previous helper rejects unknown RPC keys.

## Checks and recovery

~~~sh
docker ps --filter label=com.docker.compose.project=waillet
curl -fsS -o /dev/null -w '%{http_code}\n' https://waillet-be.coffer.so/ready
docker exec waillet-api-1 waillet-smoke
docker exec waillet-telegram-1 telegram --health
docker logs --tail 40 waillet-api-1
journalctl -u waillet-cd --since today
tail -20 /var/log/nginx/waillet-cd.log
journalctl -t waillet-release --since today
python3 -c 'import json; d=json.load(open("/var/lib/waillet/current.json")); print(d["sha"], d["github"])'
~~~

Expect three healthy containers and HTTP 204. The probe creates a throwaway wallet identity, signs a login challenge, sends one metered chat and resets it. No transaction is submitted. The signed release record includes the GitHub run ID. A null GitHub field means the host has only been bootstrapped manually. A failed configuration check leaves the previous API running. A failed replacement attempts to restore the prior deployment using its existing mounts.

To roll back an application release, revert the affected change in Git and push the reviewed revert to main. For emergency bootstrap, copy a reviewed x86-64 release.tar.gz using SSH, verify its digest and run the following as root. The archive must contain only cwallet-backend, telegram and waillet-smoke at the root, in the format used by the workflow. This command trusts the administrator's offline verification.

~~~sh
cd /opt/waillet
python3 -I deploy/release.py bootstrap "$VERIFIED_GIT_SHA" /root/waillet-bootstrap/release.tar.gz
~~~

Back up PostgreSQL before a schema change. Keep dumps encrypted and access-controlled. To restore into an empty Waillet database, stop the API and watcher, then use the second command. Do not pipe a dump through terminal output. Check row counts and rerun apply and the health probes afterwards.

~~~sh
umask 077
docker exec -u postgres waillet-db-1 pg_dump -U postgres -d waillet -Fc \
  --no-owner --no-acl --exclude-table-data=public.challenges > "$BACKUP"
# Restore on the empty destination only
docker exec -i -u postgres waillet-db-1 pg_restore -U postgres -d waillet \
  --role=waillet --no-owner --no-acl --single-transaction --exit-on-error < "$BACKUP"
~~~

## Runtime isolation

The local and production profiles inherit the same limits from [compose.yaml](../compose.yaml). CPU values are ceilings per container. Both soft and hard limits on open files apply per process.

| Service | CPUs | Memory | PIDs | Open files |
|---|---:|---:|---:|---:|
| PostgreSQL | 0.50 | 260 MiB | 128 | 4,096 |
| API | 1.00 | 240 MiB | 96 | 4,096 |
| Telegram | 0.25 | 90 MiB | 64 | 4,096 |

The production API and Telegram images use a scratch filesystem containing three binaries, glibc runtime libraries, DNS configuration and license text. They have no shell or package manager. Both run as 10001:10001 with a read-only root filesystem, all capabilities dropped, no new privileges and an active seccomp filter. PostgreSQL uses a separate container. Only the API sees its Unix socket. Neither runtime has a Docker socket. The watcher alone has a bounded temporary heartbeat directory.

After readiness and before recording a new release, `deploy/isolation.py` checks all three containers' health and configured resource limits twice. It checks PostgreSQL network isolation and the API and watcher processes, UID/GID, namespaces, credentials, mounts, ports and selected forbidden paths. Missing evidence rejects the candidate and triggers application rollback. To repeat on the host as root, run

~~~sh
cd /opt/waillet
python3 -I -c 'import sys; sys.path.insert(0,"/opt/waillet"); from deploy.isolation import assert_runtime; assert_runtime()'
~~~

The check is specific to the production topology. Review intentional Compose or engine changes before activation. It is a point-in-time check and does not guarantee immunity to new vulnerabilities.

## Updating pinned images

Review the [Docker Hub image index digests](https://docs.docker.com/build/building/best-practices/#pin-base-image-versions) monthly and when security fixes ship. Inspect each upstream tag with `docker buildx imagetools inspect` and confirm Linux amd64 and arm64 support. Pin the top-level digest for the Dockerfile syntax image, Rust, Debian and PostgreSQL. Change Debian in both Dockerfiles. Keep the two pulls above in sync. Run `python3 -B -m unittest discover -s tests -p isolation.py` with Compose installed.

For an existing host, pause releases, retain the previous configuration and back up PostgreSQL. Pre-pull both pinned images using the first-install commands. Install `compose.yaml`, `deploy/production.yaml`, `deploy/runtime/Dockerfile` and `deploy/isolation.py` together. Deploy a freshly built archive so the runtime uses the new Debian libraries. Allow for a brief database restart as Compose recreates the container with its existing data volume. Verify the three healthy services, isolation check and smoke probe. Application rollback leaves the database and host configuration in place.

## Release trust

[CI](../.github/workflows/deploy.yml) tests pull requests. A main push or manual main dispatch tests, builds and delivers only the three executable files. A separate job verifies the current main SHA and artifact digest, then requests a short-lived GitHub OIDC identity bound to the exact archive SHA-256. No GitHub service account has SSH access.

The unprivileged receiver and the fixed privileged helper independently verify the signed claims. After the first authenticated deployment, owner and repository IDs are pinned and release attempts must increase. Keep the receiver's state across restarts. Protect main and restrict workflow edits. Anyone who can replace production executables can use the credentials mounted in those executables' containers.

Compose, deployment scripts, host secrets, trusted image bases, Nginx and host packages are managed separately. Reinstall reviewed infrastructure changes explicitly. A Git push cannot replace the host helper. Renew the certificate with the Certbot timer and monitor the host from outside the Docker network. A bot on the same host cannot report a complete host outage.
