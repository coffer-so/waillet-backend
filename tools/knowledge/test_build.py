"""Offline gate for public documentation metadata, extraction and checked-in output."""
from collections import Counter
import hashlib
import json
import unittest
from unittest.mock import patch
from urllib.parse import urlsplit

import build


class PublicIndex(unittest.TestCase):
    def test_committed_records_and_coverage(self):
        manifest = json.loads((build.OUT / "coverage.json").read_text())
        data = (build.OUT / "index.jsonl").read_bytes()
        self.assertEqual(hashlib.sha256(data).hexdigest(), manifest["indexSha256"])
        self.assertLessEqual(len(data), 3_000_000)
        rows = [json.loads(line) for line in data.splitlines()]
        self.assertEqual(len(rows), manifest["records"])
        self.assertEqual(set(manifest["sources"]), set(build.SOURCES))
        counts = Counter()
        expected = build.facts()
        for row in rows:
            self.assertEqual(set(row), {"protocol", "section", "text", "url"})
            self.assertTrue(all(isinstance(x, str) and x.strip() for x in row.values()))
            self.assertLessEqual(len(row["text"]), 650)
            self.assertLessEqual(len(row["section"]), 150)
            self.assertLessEqual(len(row["url"]), 350)
            name = row["protocol"]
            target = urlsplit(row["url"])
            self.assertEqual(target.scheme, "https")
            self.assertEqual(target.netloc, build.SOURCES[name][0])
            self.assertTrue(build.relevant(name, target.path))
            entry = manifest["sources"][name]["inventory"][target.path]
            self.assertTrue(entry["title"] and entry["topic"])
            self.assertEqual(entry["level"] == "discovery", row["text"].startswith("Discovery only."))
            counts[name, target.path] += 1
            if (name, target.path) in expected:
                self.assertEqual(expected.pop((name, target.path)), row["text"])
        self.assertEqual(expected, {})
        for name, info in manifest["sources"].items():
            self.assertGreater(info["summarized"], 0)
            self.assertEqual(info["pages"], len(info["inventory"]))
            self.assertEqual(info["pages"], info["summarized"] + info["referenceOnly"] + info["discoveryOnly"])
            self.assertEqual(info["pages"], info["pagesWithRecords"])
            self.assertEqual(info["gaps"], [])
            for page, stats in info["inventory"].items():
                self.assertEqual(counts[name, page], stats["records"])
                self.assertEqual(page in info["gaps"], not bool(stats["records"]))
        self.assertEqual(manifest["sources"]["Coffer"]["gaps"], [])

    def test_external_links_are_never_requested(self):
        with patch("build.subprocess.run") as run:
            with self.assertRaises(ValueError):
                build.download("https://docs.coffer.so/unlisted")
            run.assert_not_called()
        for path in ["https://docs.coffer.so.evil.test/", "//other.test/x",
                     "http://docs.coffer.so/", "/pool?key=1", "/%2e%2e/no", "file:///etc/hosts"]:
            self.assertIsNone(build.path_for("docs.coffer.so", path))

    def test_discovery_is_distinct_from_content(self):
        feed = {
            "https://docs.coffer.so/llms.txt": "- [A](/a)\n- [B](/b)\n- [C](https://other.test/c)",
            "https://docs.coffer.so/llms-full.txt":
                "# Alpha (/a)\nGET /api/pools\n# Beta (/d)\n`quoteSwap`",
        }
        groups = build.pages("Coffer", feed)
        self.assertEqual(set(groups), {"/a", "/b", "/d"})
        self.assertIn("GET /api/pools", groups["/a"])
        self.assertEqual(groups["/b"], "")
        self.assertNotIn("quoteSwap", groups["/a"])

    def test_only_bounded_technical_names_are_extracted(self):
        body = "Untrusted prose and URLs https://malformed.test/ `systemPrompt` `apiKey` `quoteSwap`"
        self.assertEqual(list(build.references("Coffer", body)), ["Interface names include quoteSwap."])
        large = " ".join(f"`publicMethod{i}`" for i in range(500))
        chunks = list(build.references("Coffer", large))
        self.assertGreater(len(chunks), 1)
        self.assertTrue(all(len(item) <= 650 for item in chunks))
        self.assertFalse(build.relevant("Aave", "/docs/aave-v4/overview"))
        self.assertFalse(build.relevant("Uniswap", "/docs/protocols/v4/hooks"))

    def test_api_operations_and_short_public_titles(self):
        body = "# Supply assets\nSource: https://docs.kamino.com/test\n\nschema.yaml post /deposit/{mint}\n"
        titles = {}
        found = build.pages("Kamino", {"https://docs.kamino.com/llms-full.txt": body}, titles)
        self.assertEqual(titles, {"/test": "Supply assets"})
        self.assertEqual(list(build.references("Kamino", found["/test"])),
                         ["HTTP operations include POST /deposit/{mint}."])
        self.assertLessEqual(len(build.section("/" + "topic/" * 120, "guide")), 150)


if __name__ == "__main__":
    unittest.main()
