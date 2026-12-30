"""Refresh only library preview fingerprints on the public pack-catalog branch."""
import argparse
import hashlib
import json
import re
import subprocess
from concurrent.futures import ThreadPoolExecutor

BRANCH = "pack-catalog"


def run(*args, data=None):
    return subprocess.run(args, input=data, stdout=subprocess.PIPE, check=True).stdout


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


def refresh(catalog):
    old = catalog.get("previewHashes", {})
    sources = [entry["source"] for entry in catalog["packs"]]
    if catalog["schemaVersion"] != 1 or len(sources) > 100:
        raise ValueError("Unsupported catalog")
    with ThreadPoolExecutor(max_workers=3) as pool:
        result = dict(pool.map(lookup, sources))
    if len(result) != len(sources):
        raise ValueError("Duplicate catalog source")
    catalog["previewHashes"] = result
    print(f"{len(result)} sources, {sum(old.get(k) != v for k, v in result.items())} changed")
    return result != old


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--publish", action="store_true")
    parser.add_argument("--check", action="store_true")
    args = parser.parse_args()
    run("git", "fetch", "--no-tags", "origin", f"refs/heads/{BRANCH}:refs/remotes/origin/{BRANCH}")
    base = run("git", "rev-parse", "origin/" + BRANCH).strip().decode()
    if run("git", "ls-tree", "--name-only", base).splitlines() != [b"catalog.json"]:
        raise ValueError("Unexpected branch contents")
    catalog = json.loads(run("git", "show", base + ":catalog.json"))
    if not refresh(catalog):
        return
    if args.check:
        raise SystemExit("Catalog refresh required")
    if not args.publish:
        return
    data = (json.dumps(catalog, ensure_ascii=False, indent=2) + "\n").encode()
    if len(data) > 2 * 1024 * 1024:
        raise ValueError("Catalog too large")
    blob = run("git", "hash-object", "-w", "--stdin", data=data).strip()
    tree = run("git", "mktree", data=b"100644 blob " + blob + b"\tcatalog.json\n").strip()
    commit = run("git", "commit-tree", tree.decode(), "-p", base,
                 "-m", "Refresh verified library preview fingerprints").strip().decode()
    # A concurrent catalog edit rejects this ordinary fast-forward push.
    run("git", "push", "origin", commit + ":refs/heads/" + BRANCH)


if __name__ == "__main__":
    main()
