"""Switch a reviewed pack-latest manifest after payload delivery and confirm its catalog card."""
import argparse
import hashlib
import json
from pathlib import Path
import re
import tempfile
from datetime import datetime, timezone, timedelta

if __package__:
    from . import audit_catalog_cards as cards
    from .catalog_previews import digest, run, snapshot, synchronize, target
else:
    import audit_catalog_cards as cards
    from catalog_previews import digest, run, snapshot, synchronize, target


def assets(repo):
    target(repo)
    api = f"repos/MarkZamore/{repo}/releases/tags/pack-latest"
    rows = json.loads(run("gh", "api", api, "-H", "Cache-Control: no-cache"))["assets"]
    return {row["name"]: row for row in rows if row["state"] == "uploaded"}


def check_baseline(rows, previous, sha):
    if not digest(previous):
        raise ValueError("Supply baseline SHA-256")
    backup = rows.get("previous-" + previous + ".json")
    old = rows.get("pack-manifest.json", backup)
    if old is None or old["digest"] not in ("sha256:" + previous, "sha256:" + sha):
        raise ValueError("Unexpected live manifest")
    if backup and backup["digest"] != "sha256:" + previous:
        raise ValueError("Unexpected backup manifest")
    return old


def switch(repo, raw, previous, entry):
    """Switch only. Both publishers must reconcile the catalog before cleanup."""
    if cards.source_key(entry) != target(repo):
        raise ValueError("Unexpected repository")
    candidate = json.loads(raw)
    cards.validate_schema(candidate)
    name = candidate["library"]["name"]
    if not re.fullmatch("library-[a-f0-9]{64}[.]zip", name):
        raise ValueError("Invalid library name")
    base = f"https://github.com/MarkZamore/{repo}/releases/download/pack-latest/"
    cards.validate_card(entry, candidate, cards.download(base + name))
    sha = hashlib.sha256(raw).hexdigest()
    api = f"repos/MarkZamore/{repo}/releases"
    def rename(row, new):
        run("gh", "api", api + "/assets/" + str(row["id"]), "-X", "PATCH", "-f", "name=" + new)
    live = "pack-manifest.json"
    stage = "candidate-" + sha + ".json"
    backup = "previous-" + previous + ".json"
    rows = assets(repo)
    old = check_baseline(rows, previous, sha)
    if rows.get(live, {}).get("digest") != "sha256:" + sha:
        if stage not in rows:
            root = Path(__file__).resolve().parents[1] / "artifacts/agent-runs"
            root.mkdir(exist_ok=True, parents=True)
            with tempfile.TemporaryDirectory(dir=root, prefix="manifest-") as temp:
                now = datetime.now(timezone.utc)
                (Path(temp) / "RUN.json").write_text(json.dumps(dict(owner="publish_pack_manifest",
                    created=now.isoformat(), deleteBy=(now + timedelta(minutes=10)).isoformat(),
                    purpose="Manifest upload", expectedBytes=len(raw), results=["public manifest"])))
                file = Path(temp) / stage
                file.write_bytes(raw)
                run("gh", "release", "upload", "pack-latest", str(file), "-R", "MarkZamore/" + repo)
        rows = assets(repo)
        if rows[stage]["digest"] != "sha256:" + sha or rows[stage]["size"] != len(raw):
            raise ValueError("Staged bytes differ")
        if check_baseline(rows, previous, sha)["id"] != old["id"]:
            raise ValueError("Concurrent manifest replacement")
        try:
            if live in rows:
                rename(old, backup)
            rename(rows[stage], live)
        except Exception:
            current = assets(repo)
            if live not in current and current.get(backup, {}).get("id") == old["id"]:
                rename(old, live)
            raise
    return sha


def cleanup(repo, previous, sha):
    api = f"repos/MarkZamore/{repo}/releases"
    live = "pack-manifest.json"
    backup = "previous-" + previous + ".json"
    rows = assets(repo)
    if rows[live]["digest"] != "sha256:" + sha:
        raise ValueError("Superseded during verification")
    if backup in rows:
        if rows[backup]["digest"] != "sha256:" + previous:
            raise ValueError("Backup changed during verification")
        try:
            run("gh", "api", api + "/assets/" + str(rows[backup]["id"]), "-X", "DELETE", "--silent")
        except Exception:
            if backup in assets(repo):
                raise


def publish(repo, raw, previous):
    key = target(repo)
    _, index = snapshot()
    entry, = [item for item in index["packs"] if cards.source_key(item) == key]
    sha = switch(repo, raw, previous, entry)
    synchronize(True, key, sha)
    cleanup(repo, previous, sha)
    print("Verified manifest and catalog:", key, sha)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--repo", required=True)
    parser.add_argument("--manifest", type=Path, required=True)
    parser.add_argument("--previous-sha256", required=True)
    args = parser.parse_args()
    publish(args.repo, args.manifest.read_bytes(), args.previous_sha256)
