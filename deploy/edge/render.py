"""Generate Nginx config from a validated hostname and reviewed Cloudflare ranges."""
import ipaddress
from pathlib import Path
import re
import sys

ROOT = Path(__file__).resolve().parent


def render(host, tls=False):
    if (len(host) > 253 or not re.fullmatch(
            r"(?:[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?\.)+[a-z]{2,63}", host)):
        raise ValueError("Expected a lowercase fully qualified DNS name")
    networks = [ipaddress.ip_network(line) for line in (ROOT / "cloudflare.txt").read_text().splitlines()]
    if ({n.version for n in networks} != {4, 6}
            or any(not n.is_global or n.prefixlen < 8 for n in networks)):
        raise ValueError("Expected public IPv4 and IPv6 Cloudflare ranges")
    config = (ROOT / "http.conf.in").read_text()
    if tls:
        config += (ROOT / "tls.conf.in").read_text()
    trust = "\n".join(f"    set_real_ip_from {n};" for n in networks)
    return config.replace("@HOST@", host).replace("@CLOUDFLARE@", trust)


if __name__ == "__main__":
    print(render(sys.argv[1], sys.argv[2] == "tls"), end="")
