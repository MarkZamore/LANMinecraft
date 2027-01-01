"""Switch a reviewed pack-latest manifest after payload delivery and confirm its catalog card."""
import argparse
import hashlib
import json
from pathlib import Path
import re
import tempfile
from datetime import datetime, timezone, timedelta

import audit_catalog_cards as cards
from catalog_previews import digest, run, snapshot, synchronize, target


def publish(repo, raw, previous):
    key = target(repo)
    if not digest(previous):
        raise ValueError("Supply baseline SHA-256")
    _, index = snapshot()
    entry, = [item for item in index["packs"] if cards.source_key(item) == key]
    candidate = json.loads(raw)
    cards.validate_schema(candidate)
    name = candidate["library"]["name"]
    if not re.fullmatch("library-[a-f0-9]{64}[.]zip", name):
        raise ValueError("Invalid library name")
    base = f"https://github.com/MarkZamore/{repo}/releases/download/pack-latest/"
    cards.validate_card(entry, candidate, cards.download(base + name))
    sha = hashlib.sha256(raw).hexdigest()
    api = f"repos/MarkZamore/{repo}/releases"
    def assets():
        rows = json.loads(run("gh", "api", api + "/tags/pack-latest"))["assets"]
        return {row["name"]: row for row in rows if row["state"] == "uploaded"}
    def rename(row, new):
        run("gh", "api", api + "/assets/" + str(row["id"]), "-X", "PATCH", "-f", "name=" + new)
    live = "pack-manifest.json"
    stage = "candidate-" + sha + ".json"
    backup = "previous-" + previous + ".json"
    rows = assets()
    old = rows.get(live, rows.get(backup))
    if old is None or old["digest"] not in ("sha256:" + previous, "sha256:" + sha):
        raise ValueError("Unexpected live manifest")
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
        rows = assets()
        if rows[stage]["digest"] != "sha256:" + sha or rows[stage]["size"] != len(raw):
            raise ValueError("Staged bytes differ")
        if live in rows:
            if rows[live]["id"] != old["id"]:
                raise ValueError("Concurrent manifest replacement")
            rename(old, backup)
        try:
            rename(rows[stage], live)
        except Exception:
            if live not in assets():
                rename(old, live)
            raise
    synchronize(True, key, sha)
    rows = assets()
    if rows[live]["digest"] != "sha256:" + sha:
        raise ValueError("Superseded during verification")
    if backup in rows and rows[backup]["digest"] == "sha256:" + previous:
        try:
            run("gh", "api", api + "/assets/" + str(rows[backup]["id"]), "-X", "DELETE", "--silent")
        except Exception:
            if backup in assets():
                raise
    print("Verified manifest and catalog:", key, sha)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--repo", required=True)
    parser.add_argument("--manifest", type=Path, required=True)
    parser.add_argument("--previous-sha256", required=True)
    args = parser.parse_args()
    publish(args.repo, args.manifest.read_bytes(), args.previous_sha256)
