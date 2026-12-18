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
        handlers = re.findall(r'\.route\(\s*"(/[^"]+)",\s*(get|post|faq::endpoint)\(', rust)
        routes = {("POST" if handler == "faq::endpoint" else handler.upper(), path)
                  for path, handler in handlers}
        self.assertIn(("/v1/coffer/faq", "faq::endpoint"), handlers)
        faq = (ROOT / "server/src/faq.rs").read_text()
        self.assertRegex(faq, r"post\(ask\)\s*\.options\(")
        documented = set(re.findall(r"^\| `(GET|POST) (/\S+?)` \|", DOC, re.M))
        self.assertIn(("GET", "/v1/metadata/coffer-sol-usdc.json"), routes)
        self.assertEqual(len(routes), 10)
        self.assertEqual(routes, documented)
        self.assertTrue(all(isinstance(item, dict) for item in EXAMPLES))
        self.assertGreaterEqual(len(EXAMPLES), 17)

    def test_lp_metadata_fixture(self):
        metadata = next(obj for obj in EXAMPLES if obj.get("symbol") == "cLP")
        self.assertEqual(set(metadata), {"name", "symbol", "description"})
        self.assertEqual(metadata["name"], "Coffer SOL-USDC 50/50")
        for value in metadata.values():
            self.assertIsInstance(value, str)
            self.assertTrue(value.strip())
            self.assertNotIn("://", value)

    def test_signin_fixture(self):
        login = next(obj for obj in EXAMPLES if "signature" in obj)
        message = "\n".join(["CWallet login v1", "Network: solana:mainnet", "Audience: cwallet-agent",
                             "Address: " + login["address"], "Device: " + login["device"],
                             "Nonce: " + login["nonce"]])
        self.assertIn("```text\n" + message + "\n```", DOC)
        key = Ed25519PublicKey.from_public_bytes(public_key(login["address"]))
        key.verify(base64.b64decode(login["signature"], validate=True), message.encode())

    def test_public_faq_fixtures(self):
        sections = DOC.split("## Public Coffer FAQ\n", 1)[1].split("\n## ", 1)[0]
        request, response = [json.loads(body) for body in
                             re.findall(r"^```json\n(.*?)\n```", sections, re.M | re.S)]
        self.assertEqual(set(request), {"question"})
        self.assertIsInstance(request["question"], str)
        self.assertTrue(request["question"].strip())
        self.assertLessEqual(len(request["question"]), 600)
        self.assertLessEqual(len(json.dumps(request).encode()), 8192)
        for rule in ("600 Unicode", "8,192 bytes", "5 seconds between admissions",
                     "60 admissions per IP per rolling hour", "50 overall per rolling minute",
                     'get("Retry-After")'):
            self.assertIn(rule, sections)
        self.assertEqual(set(response), {"answer"})
        self.assertIsInstance(response["answer"], str)
        self.assertIn("Coffer", response["answer"])
        self.assertLessEqual(len(response["answer"]), 800)
        self.assertEqual(response["answer"], " ".join(response["answer"].split()))
        url = "https://waillet-be.coffer.so/v1/coffer/faq"
        self.assertIn(f'fetch("{url}"', sections)
        self.assertIn('credentials: "omit"', sections)
        self.assertIn('JSON.stringify({question})', sections)
        self.assertIn('askCoffer(' + json.dumps(request["question"]) + ')', sections)
        readme = (ROOT / "README.md").read_text()
        self.assertIn(f"curl -i {url}", readme)
        self.assertIn("--data '" + json.dumps(request, separators=(",", ":")) + "'", readme)

    def test_proposal_fixture(self):
        replies = [obj for obj in EXAMPLES if "answer" in obj and "session" in obj]
        self.assertGreaterEqual(len(replies), 5)
        self.assertEqual(sum("answer" in obj for obj in EXAMPLES), len(replies) + 1)
        self.assertTrue(any(reply["suggestions"] for reply in replies))
        for reply in replies:
            self.assertEqual(set(reply), {"session", "plan", "answer", "action", "suggestions"})
            self.assertIn(reply["action"], (None, "coffer", "jupiter", "kamino", "avalanche"))
            self.assertIsInstance(reply["suggestions"], list)
            self.assertLessEqual(len(reply["suggestions"]), 3)
            for item in reply["suggestions"]:
                self.assertEqual(set(item), {"command", "demo"})
                self.assertIsInstance(item["demo"], bool)
                self.assertIsInstance(item["command"], str)
                self.assertTrue(item["command"].strip())
            if reply["plan"] is not None and reply["action"] is not None:
                self.assertEqual(reply["action"], "avalanche")
                self.assertIn(reply["plan"]["kind"], ("avalanche-swap", "avalanche-aave"))
                self.assertEqual(reply["plan"]["chainId"], 43114)
        plan = next(item["plan"] for item in replies if item["plan"] and item["action"] is None)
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
