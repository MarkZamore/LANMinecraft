"""Refresh only library preview fingerprints on the public pack-catalog branch."""
import argparse
import base64
import time
import hashlib
import json
import re
import subprocess
from concurrent.futures import ThreadPoolExecutor

BRANCH = "pack-catalog"


def run(*args, data=None):
    return subprocess.run(args, input=data, stdout=subprocess.PIPE, check=True, timeout=90).stdout


def digest(value):
    return isinstance(value, str) and re.fullmatch("[a-f0-9]{64}", value)


def lookup(source):
    parts = [source[key] for key in ("owner", "repo", "tag")]
    if not all(re.fullmatch(r"[\w.-]{1,100}", p, re.ASCII) and p not in (".", "..") for p in parts):
        raise ValueError("Invalid catalog source")
    owner, repo, tag = parts
    key = "/".join(parts)
    api = f"repos/{owner}/{repo}/releases"
    asset, = json.loads(run("gh", "api", f"{api}/tags/{tag}", "--jq",
                            '[.assets[]|select(.name=="pack-manifest.json" and .state=="uploaded")]'))
    expected = (asset.get("digest") or "").removeprefix("sha256:")
    if digest(expected):
        return key, expected
    raw = run("gh", "api", f"{api}/assets/{int(asset['id'])}", "-H", "Accept: application/octet-stream")
    sha = hashlib.sha256(raw).hexdigest()
    if len(raw) != asset["size"] or (expected and expected != sha):
        raise ValueError("Release changed during synchronization: " + key)
    return key, sha


def refresh(catalog, required=None, expected=None, *, pins=None):
    old = catalog.get("previewHashes", {})
    sources = [entry["source"] for entry in catalog["packs"]]
    if not sources or catalog["schemaVersion"] != 1 or len(sources) > 100:
        raise ValueError("Unsupported catalog")
    with ThreadPoolExecutor(max_workers=3) as pool:
        result = dict(pool.map(lookup, sources))
    if len(result) != len(sources):
        raise ValueError("Duplicate catalog source")
    if required and required not in result:
        raise ValueError("Pack is not registered: " + required)
    if expected and result[required] != expected:
        raise ValueError("Another manifest is live: " + required)
    for key, sha in (pins or {}).items():
        if not digest(sha) or result.get(key) != sha:
            raise ValueError("Missing or superseded manifest: " + key)
    catalog["previewHashes"] = result
    print(f"{len(result)} sources, {sum(old.get(k) != v for k, v in result.items())} changed")
    return result != old


API = "repos/MarkZamore/LANMinecraft/contents/catalog.json"
RETRY = (OSError, subprocess.SubprocessError, ValueError, KeyError, TypeError)


def snapshot():
    response = json.loads(run("gh", "api", API + "?ref=" + BRANCH + "&t=" + str(time.time_ns()),
                              "-H", "Cache-Control: no-cache"))
    raw = base64.b64decode(response["content"])
    if response["encoding"] != "base64" or len(raw) != response["size"]:
        raise ValueError("Incomplete public catalog")
    return response["sha"], json.loads(raw)


def write(sha, catalog):
    raw = (json.dumps(catalog, ensure_ascii=False, indent=2) + "\n").encode()
    if len(raw) >= 1024 * 1024:
        raise ValueError("Catalog exceeds GitHub Contents API limit")
    # Compare-and-swap only this file. A stale SHA causes a fresh read and merge.
    body = dict(branch=BRANCH, sha=sha, message="Refresh verified library preview fingerprints",
                content=base64.b64encode(raw).decode("ascii"))
    run("gh", "api", API, "--method", "PUT", "--input", "-", data=json.dumps(body).encode())


def target(repo):
    if not re.fullmatch("[A-Za-z0-9][A-Za-z0-9._-]{0,99}", repo):
        raise ValueError("Invalid repository")
    return f"MarkZamore/{repo}/pack-latest"


def verify_card(catalog, key):
    if __package__:
        from . import audit_catalog_cards as cards
    else:
        import audit_catalog_cards as cards
    entry, = [row for row in catalog["packs"] if cards.source_key(row) == key]
    print(cards.inspect(entry, catalog["previewHashes"]), flush=True)


def synchronize(publish=False, required=None, expected=None, attempts=5, *, pins=None):
    for attempt in range(attempts):
        try:
            sha, catalog = snapshot()
            changed = refresh(catalog, required, expected, pins=pins)
            if changed:
                if not publish:
                    raise ValueError("Catalog refresh required")
                write(sha, catalog)
            # Never acknowledge a PUT response alone, including after a lost response.
            after, current = snapshot()
            if current != catalog or refresh(current, required, expected, pins=pins) or snapshot()[0] != after:
                raise ValueError("Catalog or manifest changed during verification")
            if required:
                verify_card(current, required)
            return
        except RETRY as error:
            if attempt + 1 == attempts:
                raise
            print("Rechecking live catalog:", error, flush=True)
            time.sleep(2 ** attempt)


def wait_preview(key, seconds):
    # A pack's GITHUB_TOKEN cannot write to the launcher's repository.
    deadline = time.monotonic() + seconds
    pinned = None
    while True:
        try:
            _, catalog = snapshot()
            source, = [e["source"] for e in catalog["packs"]
                       if "/".join(e["source"][k] for k in ("owner", "repo", "tag")) == key]
            live = lookup(source)[1]
            if pinned is None:
                pinned = live
                print("Waiting for", key, live, flush=True)
            if live != pinned:
                raise SystemExit("This release has been superseded")
            if catalog.get("previewHashes", {}).get(key) == live and lookup(source)[1] == live:
                verify_card(catalog, key)
                print("Verified", key, live)
                return
        except RETRY as error:
            print("Preview not confirmed:", error, flush=True)
        if time.monotonic() >= deadline:
            raise SystemExit("Catalog mismatch. Run LANMinecraft catalog-previews.yml and recheck.")
        time.sleep(45)


def watch(repo, run_id):
    path = f"repos/MarkZamore/{repo}/actions/runs/{run_id}"
    for _ in range(480):
        details = json.loads(run("gh", "api", path))
        finished = details["status"] == "completed"
        if finished or json.loads(run("gh", "api", path + "/jobs", "--jq",
                                     '[.jobs[]|select(.name|contains("Confirm library preview"))]|length')):
            synchronize(True, target(repo))
            if finished:
                if details["conclusion"] != "success":
                    raise SystemExit("Publication workflow failed, catalog reconciled")
                return
        time.sleep(20)
    raise SystemExit("Publication workflow timed out")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--publish", action="store_true")
    mode.add_argument("--check", action="store_true")
    mode.add_argument("--wait", type=int)
    mode.add_argument("--watch-run", type=int)
    parser.add_argument("--repo")
    parser.add_argument("--expected-sha256")
    args = parser.parse_args()
    required = target(args.repo) if args.repo else None
    if args.expected_sha256 is not None and (not required or not digest(args.expected_sha256)):
        parser.error("Provide --repo and a lowercase SHA-256")
    if args.wait is not None or args.watch_run is not None:
        if not required or args.expected_sha256 is not None:
            parser.error("Use --repo with wait/watch")
        if args.wait is not None:
            return wait_preview(required, args.wait)
        return watch(args.repo, args.watch_run)
    if args.publish or args.check:
        synchronize(args.publish, required, args.expected_sha256)
    else:
        refresh(snapshot()[1], required, args.expected_sha256)


if __name__ == "__main__":
    main()
