"""Offline smoke checks for the wallet UI v1 schema and unsigned examples."""
import base64
from decimal import Decimal
import json
from pathlib import Path
import unittest
from uuid import UUID


DOCS = Path(__file__).resolve().parents[1] / "docs"
SCHEMA = json.loads((DOCS / "wallet-ui.schema.json").read_text())
DEFS = SCHEMA["$defs"]
EXAMPLES = {p.stem: json.loads(p.read_text()) for p in (DOCS / "examples").glob("*.json")}


class WalletUI(unittest.TestCase):
    def assert_fields(self, doc, schema):
        self.assertFalse(schema["additionalProperties"])
        self.assertLessEqual(set(schema["required"]), set(doc))
        self.assertLessEqual(set(doc), set(schema["properties"]))

    def test_schema_references(self):
        self.assertEqual(SCHEMA["$schema"], "https://json-schema.org/draft/2020-12/schema")

        def walk(node):
            if isinstance(node, dict):
                if "$ref" in node:
                    self.assertIn(node["$ref"], refs)
                for child in node.values():
                    walk(child)
            elif isinstance(node, list):
                for child in node:
                    walk(child)

        refs = {f"#/$defs/{name}" for name in DEFS}
        walk(SCHEMA)

    def test_blocks(self):
        seen = set()
        for name, response in EXAMPLES.items():
            with self.subTest(name=name):
                self.assert_fields(response, SCHEMA)
                ui = response["ui"]
                self.assert_fields(ui, DEFS["ui"])
                self.assertEqual(ui["version"], 1)
                self.assertEqual(UUID(ui["id"]).version, 4)
                self.assertEqual(UUID(response["session"]).version, 4)
                blocks = ui["blocks"]
                self.assertEqual(blocks[0], {"type": "text", "source": "answer"})
                self.assertLessEqual(len(blocks), 5 if "event" in response else 4)
                self.assertEqual(len({b["type"] for b in blocks}), len(blocks))
                for block in blocks:
                    self.assert_fields(block, DEFS[block["type"]])
                    seen.add(block["type"])
                    if "source" in block and block["type"] != "opportunities":
                        self.assertTrue(response[block["source"]])
                    if block["type"] == "builder":
                        self.assertIsNone(response["plan"])
        self.assertEqual(seen, {"text", "portfolio", "positions", "transaction", "builder",
                                "suggestions", "quotes", "priceChanges", "opportunities"})

    def test_transactions(self):
        for kind in ("solana-send", "avalanche-send", "avalanche-aave", "avalanche-swap"):
            with self.subTest(kind=kind):
                response = EXAMPLES[kind]
                plan, ui = response["plan"], response["ui"]
                self.assert_fields(plan, DEFS[kind])
                block = ui["blocks"][1]
                self.assertEqual((block["type"], block["kind"]), ("transaction", kind))
                self.assertEqual(ui["chain"], kind.split("-")[0])
                self.assertEqual(ui["account"], plan.get("sender", plan.get("from")))
                self.assertEqual(block["expiresAt"], min(ui["issuedAt"] + 45, plan.get("deadline", 2**64)))
                approvals = [key for key in ("approvalReset", "approval") if plan.get(key)]
                self.assertEqual(block["steps"], approvals + ["plan"])
                for key in approvals:
                    self.assert_fields(plan[key], DEFS["approval"])
                    self.assertEqual(plan[key]["spender"], plan["to"])
                    self.assertEqual(plan[key]["amount"], "0" if key == "approvalReset" else plan["amount"])
                if ui["chain"] == "solana":
                    raw = base64.b64decode(plan["message"], validate=True)
                    self.assertEqual(int.from_bytes(raw[-8:], "little"), int(plan["amount"]))
                else:
                    self.assertEqual(plan["chainId"], 43114)
                    self.assertTrue(bytes.fromhex(plan["data"][2:]))
                    preview = plan["preflight"] == "insufficient-balance"
                    self.assertEqual(block["control"], "preview" if preview else "review")

    def test_portfolios(self):
        for name in ("solana-portfolio", "avalanche-portfolio", "unavailable",
                     "wallet-open", "wallet-open-unavailable"):
            with self.subTest(name=name):
                ui = EXAMPLES[name]["ui"]
                portfolio, positions = ui["blocks"][1:3]
                self.assert_fields(positions["sources"], DEFS[ui["chain"] + "Sources"])
                missing = 0
                for token in portfolio["tokens"]:
                    self.assert_fields(token, DEFS["token"])
                    self.assertIsInstance(token["amount"], str)
                    if token["flagged"]:
                        self.assertIsNone(token["priceUsd"])
                    if token["valueUsd"] is None:
                        missing += int(token["amount"]) != 0
                    else:
                        value = Decimal(token["amount"]).scaleb(-token["decimals"]) * Decimal(token["priceUsd"])
                        self.assertEqual(Decimal(token["valueUsd"]), value)
                self.assertEqual(portfolio["unpriced"], missing)
                complete = portfolio["coverage"] == "complete" and not missing
                self.assertEqual(portfolio["totalUsd"], portfolio["knownUsd"] if complete else None)

    def test_wallet_open(self):
        welcome = EXAMPLES["wallet-open"]
        schema = DEFS["walletOpenRequest"]
        self.assertNotIn("message", schema["properties"])
        requests = schema["examples"]
        self.assertEqual(len(requests), 2)
        for req, name in zip(requests, ("wallet-open", "wallet-open-unavailable")):
            response = EXAMPLES[name]
            self.assert_fields(req, schema)
            self.assertEqual(req["session"], response["session"])
            self.assertEqual(req["event"], response["event"])
            self.assertEqual(req["storageVersion"], response["storageVersion"])
            self.assertEqual(req["uiVersion"], response["ui"]["version"])
            self.assertEqual(req.get("chain", "solana"), response["ui"]["chain"])
            if "evm_address" in req:
                self.assertEqual(req["evm_address"], response["ui"]["account"])
        self.assertEqual((welcome["event"], welcome["storageVersion"]), ("wallet_open", 1))
        self.assertIsNone(welcome["action"])
        self.assertIsNone(welcome["plan"])
        blocks = welcome["ui"]["blocks"]
        self.assertEqual([b["type"] for b in blocks],
                         ["text", "portfolio", "positions", "priceChanges", "opportunities"])
        prices = {t["asset"]: Decimal(t["priceUsd"]) for t in blocks[1]["tokens"]}
        self.assertEqual(blocks[3]["periodHours"], 24)
        self.assertLessEqual(len(blocks[3]["items"]), 30)
        for change in blocks[3]["items"]:
            pct = (prices[change["asset"]] / Decimal(change["priceThenUsd"]) - 1) * 100
            self.assertEqual(pct, change["changePct"])
        pools = blocks[4]["items"]
        for category in ("lending", "dex"):
            self.assertLessEqual(sum(p["category"] == category for p in pools), 2)
        for pool in pools:
            self.assertEqual(str(UUID(pool["pool"])), pool["pool"])

    def test_wallet_open_without_sources(self):
        response = EXAMPLES["wallet-open-unavailable"]
        _, wallet, positions, changes, offers = response["ui"]["blocks"]
        self.assertIsNone(response["plan"])
        self.assertIsNone(response["action"])
        self.assertEqual(wallet["coverage"], "unavailable")
        self.assertIsNone(wallet["knownUsd"])
        self.assertTrue(all(source is None for source in positions["sources"].values()))
        self.assertEqual(changes["items"], [])
        self.assertEqual(offers["items"], [])
        self.assertIsNone(offers["asOf"])


if __name__ == "__main__":
    unittest.main()
