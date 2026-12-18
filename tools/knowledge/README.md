# Public wallet reference

Run from the repository root with Python 3.10+ and curl.

```sh
python3 -B tools/knowledge/build.py
python3 -B -m unittest discover -s tools/knowledge -p 'test_*.py'
git diff -- server/knowledge/sources
```

The build only downloads the fixed HTTPS sources in `build.py`. Each response has an 8 MiB limit. Redirects fail closed. No URL from a user, an index or a documentation page is fetched. Raw pages stay in memory. Offline tests inspect the checked-in JSONL and its matching manifest.

Review the original public page before editing a one-line English summary in `facts.txt`. A protocol heading selects the official host. Each following line contains the public path and a short paraphrase. The build rejects missing reviewed paths. Keep current rates, balances, instructions to models, credentials and copied paragraphs out of these records.

The JSONL combines those summaries with extracted public interface names and HTTP operations. Section labels come from document paths. Treat a technical name as a lookup hint. A mention in docs does not establish that the wallet supports the operation. For verification, follow the linked official page and confirm the network and deployment.

The coverage report records the UTC retrieval date, input hashes, page inventory, sections, missing records and output digest. A page may be listed without a public body in the export. An indexed page can have reference names only. Check the summarized count for substantive explanations. Scopes for Avalanche are intentionally version-specific. Rebuilding with changed upstream exports can change the inventory and the index.

Each in-scope URL has a topic and short title in the manifest. Titles fall back to a normalized path label if a heading is absent or unsuitable. A page at level `summary` has an authored explanation, `reference` has technical names only, and `discovery` has a navigation record prefixed with `Discovery only.` Exclude discovery records from answer generation. The `gaps` list concerns missing index entries. The separate `withoutExportedBody` list concerns pages whose text was absent from the source export. An index link alone does not prove that the linked page still serves a response.
