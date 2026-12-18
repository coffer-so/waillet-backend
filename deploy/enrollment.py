"""Grant or revoke the reserved inference tier from the production host."""
import argparse
import hashlib
import subprocess
import sys

ALPHABET = '123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz'


def signer_hash(address):
    # The login flow independently verifies Ed25519 ownership. No identity,
    # approval or signing material is ever provided by this admin command.
    if not 32 <= len(address) <= 44 or any(c not in ALPHABET for c in address):
        raise ValueError
    n = 0
    for c in address:
        n = n * 58 + ALPHABET.index(c)
    zeros = len(address) - len(address.lstrip("1"))
    if n == 0 or zeros + (n.bit_length() + 7) // 8 != 32:
        raise ValueError
    return hashlib.sha256(address.encode('ascii')).hexdigest()


def statement(action, address, days=None):
    key = signer_hash(address)
    if action == "grant" and type(days) is int and 1 <= days <= 90:
        # Only hex and a checked integer enter SQL. Never interpolate the address.
        return (f"INSERT INTO inference_clients(wallet_hash, expires_at) "
                f"VALUES(decode('{key}','hex'), now()+interval '{days} days') "
                "ON CONFLICT(wallet_hash) DO UPDATE SET expires_at=excluded.expires_at;")
    if action == "revoke" and days is None:
        return f"DELETE FROM inference_clients WHERE wallet_hash=decode('{key}','hex');"
    if action == "status" and days is None:
        return ("SELECT EXISTS(SELECT 1 FROM inference_clients WHERE "
                f"wallet_hash=decode('{key}','hex') AND expires_at>now());")
    raise ValueError


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("action", choices=("grant", "revoke", "status"))
    parser.add_argument("--days", type=int, help="1–90, required only for grant")
    args = parser.parse_args()
    try:
        stmt = statement(args.action, sys.stdin.readline(128).strip(), args.days)
    except ValueError:
        parser.error("Provide one public Solana signer on stdin and --days only for grant")
    subprocess.run(["/usr/bin/docker", "exec", "-i", "-u", "postgres", "waillet-db-1",
                    "psql", "-XAt", "-d", "waillet", "-v", "ON_ERROR_STOP=1"],
                   input=stmt, text=True, check=True)


if __name__ == "__main__":
    main()
