"""Offline cross-checks for the examples copied by wallet implementers."""
import base64
import json
from pathlib import Path
import re
import unittest

from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PublicKey

ROOT = Path(__file__).resolve().parents[1]
DOC = (ROOT / "SPEC.md").read_text()
EXAMPLES = [json.loads(body) for body in re.findall(r"^```json\n(.*?)\n```", DOC, re.M | re.S)]


def public_key(text):
    alphabet = "123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz"
    n = 0
    for char in text:
        n = n * 58 + alphabet.index(char)
    return n.to_bytes(32, "big")


class Contract(unittest.TestCase):
    def test_routes_match(self):
        rust = (ROOT / "server/src/lib.rs").read_text()
        routes = {(verb.upper(), path) for path, verb in re.findall(r'\.route\("(/[^"]+)", (get|post)\(', rust)}
        documented = set(re.findall(r"^\| `(GET|POST) (/\S+?)` \|", DOC, re.M))
        self.assertEqual(len(routes), 7)
        self.assertEqual(routes, documented)
        self.assertTrue(all(isinstance(item, dict) for item in EXAMPLES))
        self.assertGreaterEqual(len(EXAMPLES), 15)

    def test_signin_fixture(self):
        login = next(obj for obj in EXAMPLES if "signature" in obj)
        message = "\n".join(["CWallet login v1", "Network: solana:mainnet", "Audience: cwallet-agent",
                             "Address: " + login["address"], "Device: " + login["device"],
                             "Nonce: " + login["nonce"]])
        self.assertIn("```text\n" + message + "\n```", DOC)
        key = Ed25519PublicKey.from_public_bytes(public_key(login["address"]))
        key.verify(base64.b64decode(login["signature"], validate=True), message.encode())

    def test_proposal_fixture(self):
        replies = [obj for obj in EXAMPLES if "answer" in obj]
        for reply in replies:
            self.assertEqual(set(reply), {"session", "plan", "answer", "action"})
            self.assertTrue(reply["action"] is None or reply["plan"] is None)
        plan = next(item["plan"] for item in replies if item["plan"])
        raw = base64.b64decode(plan["message"], validate=True)
        self.assertEqual(len(raw), 150)
        self.assertEqual(raw[:4], bytes([1, 0, 1, 3]))
        self.assertEqual(raw[4:36], public_key(plan["sender"]))
        self.assertEqual(raw[36:68], public_key(plan["recipient"]))
        self.assertEqual(raw[68:132], bytes(64))  # System program and zero fixture blockhash.
        self.assertEqual(raw[132:142], bytes([1, 2, 2, 0, 1, 12, 2, 0, 0, 0]))
        self.assertEqual(int.from_bytes(raw[142:], "little"), int(plan["amount"]))


if __name__ == "__main__":
    unittest.main()
