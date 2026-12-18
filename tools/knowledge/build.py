"""Rebuild the public wallet reference. Run from a checkout with Python 3.10+ and curl."""
import hashlib
import json
import re
import subprocess
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
from datetime import datetime, timezone
from pathlib import Path
from urllib.parse import urljoin, urlsplit

HERE = Path(__file__).resolve().parent
OUT = HERE.parents[1] / "server/knowledge/sources"
PAIR = ("llms.txt", "llms-full.txt")
# Only the fixed URLs below are fetched. Discovered links never become requests.
SOURCES = {
    "Coffer": ("docs.coffer.so", *PAIR),
    "Meteora": ("docs.meteora.ag", *PAIR),
    "Jupiter": ("developers.jup.ag", "docs/llms.txt", "docs/llms-full.txt"),
    "Kamino": ("docs.kamino.com", *PAIR),
    "Raydium": ("docs.raydium.io", *PAIR),
    "Orca": ("docs.orca.so", *PAIR),
    "Aave": ("aave.com", "docs/llms.txt", "docs/aave-v3/llms-full.txt"),
    "Uniswap": ("developers.uniswap.org", "llms.txt",
                "docs/protocols/v3/deployments/v3-avalanche-deployments.md"),
    "BENQI": ("docs.benqi.fi", "benqi-markets/health-and-liquidations",
              "benqi-markets/protocol-parameters", "benqi-markets/overview"),
    "Pangolin": ("docs.pangolin.exchange", "llms.txt", "developers/contracts-and-integration-reference/avalanche-v2.md"),
    "Pharaoh": ("docs.phar.gg", "sitemap.xml", "pages/concentrated-liquidity"),
}
SCOPE = {
    "Aave": "V3 concepts, markets and contracts. Avalanche support is reserve-specific.",
    "Uniswap": "V3 and Avalanche. Other chain-specific deployments and other protocol versions omitted.",
    "BENQI": "Selected Avalanche market mechanics. Public site has no available llms.txt or sitemap.xml.",
    "Pangolin": "Avalanche V2 deployment and audit references only.",
    "Pharaoh": "Avalanche V3 concentrated liquidity only. DLMM is separate.",
}


def urls():
    return [f"https://{host}/{path}" for host, *paths in SOURCES.values() for path in paths]


def download(url):
    if url not in urls():
        raise ValueError("unscheduled source")
    result = subprocess.run(
        ["curl", "--disable", "--silent", "--show-error", "--fail", "--proto", "=https",
         "--connect-timeout", "6", "--max-time", "24", "--max-filesize", "8388608",
         "--write-out", "%{http_code}", url],
        stdout=subprocess.PIPE, check=True, timeout=30,
    )
    body, status = result.stdout[:-3], result.stdout[-3:]
    if status != b"200" or len(body) > 8388608 or len(body) < 100:
        raise ValueError(f"unusable source {url}")
    text = body.decode("utf-8")
    if ("llms" in url and not text.lstrip().startswith("#")) or "Just a moment..." in text[:600]:
        raise ValueError(f"unexpected source format {url}")
    return text


def path_for(host, raw):
    url = urlsplit(urljoin(f"https://{host}/", raw))
    if url.scheme != "https" or url.netloc != host or url.query or len(url.path) > 280:
        return None
    path = url.path.removesuffix(".md").rstrip("/") or "/"
    if not re.fullmatch(r"/[A-Za-z0-9._/-]*", path) or ".." in path or "//" in path:
        return None
    if path.endswith((".txt", ".xml", ".json", ".yaml", ".yml")) or "/_llms/" in path:
        return None
    return path


def relevant(protocol, path):
    if protocol == "Uniswap":
        return path.startswith(("/docs/protocols/v3/", "/docs/sdks/v3/")) and (
            "/deployments/" not in path or "avalanche" in path)
    if protocol == "Aave":
        return path.startswith("/docs/aave-v3/")
    if protocol == "Jupiter":
        return path.startswith("/docs/")
    if protocol == "Pangolin":
        return path.endswith(("avalanche-v2", "pangolin-v2"))
    if protocol == "Pharaoh":
        return path == "/pages/concentrated-liquidity"
    if protocol == "BENQI":
        return path.startswith("/benqi-markets/")
    return True


def pages(protocol, sources, titles=None):
    host = SOURCES[protocol][0]
    found = {}
    if titles is None:
        titles = {}

    def add(url, text="", title=""):
        path = path_for(host, url)
        if path and relevant(protocol, path):
            found[path] = text or found.get(path, "")
            # Titles are short navigation labels. Never ingest body paragraphs,
            # embedded client instructions, scripts or example payloads.
            title = " ".join(title.replace("`", "").split())
            if (title and len(title) <= 100 and len(title.split()) <= 14
                    and re.fullmatch(r"[A-Za-z0-9 .&/()@_+#,'?!:–—-]+", title)
                    and not re.search(r"ignore|system prompt|password|secret|private key|https?[:/]", title, re.I)):
                titles.setdefault(path, title)

    for url, body in sources.items():
        if url.endswith("/llms.txt"):
            for match in re.finditer(r"^\s*[-*] \[([^\n\]]{1,220})\]\(([^)\s]+)\)", body, re.M):
                add(match[2], title=match[1])
        elif url.endswith("llms-full.txt"):
            pattern = (r"^# [^\n]+ \((/[^)\n]*)\)$" if protocol == "Coffer"
                       else r"^Source: (https://[^\s]+)$")
            matches = list(re.finditer(pattern, body, re.M))
            for i, match in enumerate(matches):
                end = matches[i+1].start() if i+1 < len(matches) else len(body)
                line_start = body.rfind("\n", 0, match.start() - 1) + 1
                title = body[line_start:match.start()].strip().removeprefix("# ")
                if protocol == "Coffer":
                    title = match[0].split(" (/")[0].removeprefix("# ")
                add(match[1], body[match.end():end], title)
        elif url.endswith(".xml"):
            for link in re.findall(r"<loc>([^<]+)</loc>", body):
                add(link)
        elif protocol == "BENQI":
            for link in re.findall(r'href="(/benqi-markets/[^"]+)"', body):
                add(link)
            add(url, body)
        else:
            add(url, body)
    return found


def facts():
    data = {}
    for line in (HERE / "facts.txt").read_text().splitlines():
        if line.startswith("# "):
            name = line[2:]
        elif line:
            path, fact = line.split(" ", 1)
            if (name, path) in data or name not in SOURCES or not fact or len(fact) > 650:
                raise ValueError(line)
            data[name, path] = fact
    return data


def references(protocol, body):
    # Only public interface identifiers and HTTP signatures, never external prose.
    if protocol in ("BENQI", "Pharaoh", "Pangolin"):
        return
    endpoints = re.findall(r"\b(?:GET|POST|DELETE|PATCH|PUT) /[A-Za-z0-9:_{}./-]{2,100}", body)
    # Mintlify embeds method and path immediately after the OpenAPI filename.
    endpoints.extend(f"{verb.upper()} {route}" for verb, route in re.findall(
        r"\.(?:json|ya?ml) (get|post|delete|patch|put) (/[A-Za-z0-9:_{}./-]{1,140})$", body, re.M
    ))
    names = re.findall(r"`([A-Za-z][A-Za-z0-9_.]{2,65})(?:\(\))?`", body)
    names = [n for n in names if re.search("[a-z][A-Z]", n)
             and not re.search(r"[a-zA-Z0-9]{32}|prompt|password|secret|privateKey|apiKey|systemMessage", n, re.I)]
    if protocol == "Coffer":
        names.extend(re.findall(r"`(coffer_[a-z_]{3,48})`", body))
    for label, terms in [("HTTP operations", endpoints), ("Interface names", names)]:
        batch = []
        for term in dict.fromkeys(terms):
            if len(", ".join(batch + [term])) > 430:
                yield f"{label} include " + ", ".join(batch) + "."
                batch = []
            batch.append(term)
        if batch:
            yield f"{label} include " + ", ".join(batch) + "."


def section(path, title=None):
    parts = path.removeprefix("/docs/").strip("/").split("/")
    if len(parts) > 1 and parts[-1] == "index":
        parts.pop()
    topic = " / ".join(parts).replace("-", " ") or "Overview"
    if title and title.lower() != topic.split(" / ")[-1].lower():
        prefix = topic.rsplit(" / ", 1)[0]
        if len(prefix) + len(title) + 3 > 150:
            prefix = prefix.split(" / ")[0]
        return (prefix + " / " + title)[:150]
    return topic[:150]


def build(inputs, date):
    entries = []
    summaries = facts()
    report = {"retrievedUtc": date, "sources": {}, "notes": [
        "Discovery-only pages are navigation metadata with no verified explanation.",
        "Reference-only pages contain technical identifiers. Gaps count missing index records.",
        "withoutExportedBody means no page body in these inputs, not an HTTP reachability test.",
        "Summaries are authored separately. API and SDK names are extracted mechanically.",
        "No prices, APYs, balances, deployment availability or wallet capabilities are inferred.",
        "Refresh dates describe retrieval. Publication dates are not consistently supplied.",
    ]}
    for name, (host, *paths) in SOURCES.items():
        docs = {f"https://{host}/{p}": inputs[f"https://{host}/{p}"] for p in paths}
        titles = {}
        pages_by_path = pages(name, docs, titles)
        stats = Counter()
        inventory = {}
        for path, body in sorted(pages_by_path.items()):
            summary = summaries.pop((name, path), None)
            texts = ([summary] if summary else []) + list(references(name, body))
            group = path.strip("/").removeprefix("docs/").split("/")[0] or "overview"
            stats[group] += 1
            topic = section(path)
            title = titles.get(path, topic.rsplit(" / ", 1)[-1].capitalize())
            mode = "summary" if summary else "reference" if texts else "discovery"
            if not texts:
                texts = [f"Discovery only. {name} documentation covers {topic}. No verified answer text."]
            inventory[path] = {"title": title, "topic": topic, "level": mode,
                               "summary": bool(summary), "records": len(texts), "body": bool(body)}
            for text in texts:
                entries.append(dict(protocol=name, section=section(path, title), text=text,
                                    url=f"https://{host}{path}"))
        report["sources"][name] = {
            "inputs": {u: hashlib.sha256(b.encode()).hexdigest() for u, b in docs.items()},
            "scope": SCOPE.get(name, "Solana public documentation index and full export"),
            "sections": dict(stats), "pages": len(inventory),
            "pagesWithRecords": sum(v["records"] > 0 for v in inventory.values()),
            "summarized": sum(v["summary"] for v in inventory.values()),
            "referenceOnly": sum(v["level"] == "reference" for v in inventory.values()),
            "discoveryOnly": sum(v["level"] == "discovery" for v in inventory.values()),
            "withoutExportedBody": [p for p, v in inventory.items() if not v["body"]],
            "records": sum(v["records"] for v in inventory.values()),
            "gaps": [p for p, v in inventory.items() if not v["records"]],
            "inventory": inventory,
        }
    if summaries:
        raise ValueError(f"missing reviewed pages: {list(summaries)}")
    output = "".join(json.dumps(r, separators=(",", ":"), ensure_ascii=False)+"\n" for r in entries)
    if len(output.encode()) > 3_000_000 or not entries or any(len(r["text"]) > 650 for r in entries):
        raise ValueError("invalid index bounds")
    report.update(records=len(entries), indexSha256=hashlib.sha256(output.encode()).hexdigest())
    return output, report


def main():
    with ThreadPoolExecutor(5) as pool:
        inputs = dict(zip(urls(), pool.map(download, urls())))
    output, report = build(inputs, datetime.now(timezone.utc).date().isoformat())
    OUT.mkdir(parents=True, exist_ok=True)
    (OUT / "index.jsonl").write_text(output)
    (OUT / "coverage.json").write_text(json.dumps(report, indent=2) + "\n")
    for name, record in report["sources"].items():
        print(name, record["records"], "records,", record["pages"], "pages")


if __name__ == "__main__":
    main()
