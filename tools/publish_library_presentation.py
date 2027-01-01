"""Review a batch of library-only releases. Pass --publish to apply or resume it.

For each <root>/<pack> keep manifest.json and library.zip from the release,
plus out/pack-manifest.json and out/assets/library-<sha256>.zip. Never replace
the baselines on retry. The default mode only reads GitHub.
"""
import argparse
from concurrent.futures import ThreadPoolExecutor
from dataclasses import dataclass
import hashlib
import http.client
import io
import json
from pathlib import Path
import re
import time
import zipfile

if __package__:
    from . import audit_catalog_cards as cards, catalog_previews as previews, publish_pack_manifest as single
else:
    import audit_catalog_cards as cards
    import catalog_previews as previews
    import publish_pack_manifest as single


def sha(data):
    return hashlib.sha256(data).hexdigest()


def inventory(card):
    rows = card["mods"] + card.get("technicalMods", [])
    result = {row["id"]: (row.get("version"), row.get("isLoadedMod", True)) for row in rows}
    cards.require(len(result) == len(rows), "Duplicate visible or technical ID")
    return result


@dataclass(frozen=True)
class Release:
    entry: dict
    previous: str
    raw: bytes
    archive: Path

    @property
    def repo(self):
        return self.entry["source"]["repo"]

    @property
    def key(self):
        return previews.target(self.repo)


def prepare(folder, catalog):
    before = (folder / "manifest.json").read_bytes()
    old = json.loads(before)
    raw = (folder / "out/pack-manifest.json").read_bytes()
    new = json.loads(raw)
    cards.validate_schema(new)
    cards.require(re.fullmatch("[a-f0-9]{40}", new["revision"]) and
                  old | {"revision": new["revision"], "library": new["library"]} == new,
                  f"{folder.name}: unexpected manifest changes")
    # packId can predate the stable catalog ID. Match the original signed-off card instead.
    data = (folder / "library.zip").read_bytes()
    cards.require(sha(data) == old["library"]["sha256"], "Wrong baseline ZIP")
    with zipfile.ZipFile(io.BytesIO(data)) as z:
        cards.require(z.getinfo("library.json").file_size <= cards.LIMIT, "Oversized baseline")
        identity = json.loads(z.read("library.json"))["id"]
    entry, = [e for e in catalog["packs"] if identity in (e["id"], e.get("legacyId"))]
    baseline = cards.validate_card(entry, old, data)
    descriptor = new["library"]
    cards.require(previews.digest(descriptor["sha256"]) and
                  descriptor["name"] == f"library-{descriptor['sha256']}.zip", "Unexpected ZIP name")
    archive = folder / "out/assets" / descriptor["name"]
    candidate = cards.validate_card(entry, new, archive.read_bytes())
    cards.require(identity == candidate["id"] and inventory(baseline) == inventory(candidate),
                  f"{folder.name}: changed IDs, versions or loaded flags")
    release = Release(entry, sha(before), raw, archive)
    cards.require(cards.source_key(entry) == release.key, "Unsupported repository owner or tag")
    return release


def check(release, upload=False):
    rows = single.assets(release.repo)
    single.check_baseline(rows, release.previous, sha(release.raw))
    candidate = json.loads(release.raw)
    descriptor = candidate["library"]
    name = descriptor["name"]
    if upload:
        card = cards.validate_card(release.entry, candidate, release.archive.read_bytes())
        source = f"repos/MarkZamore/{release.repo}/contents/library/presentation.json"
        cards.check_presentation(card, cards.api(source + "?ref=" + candidate["revision"]))
    if upload and name not in rows:
        previews.run("gh", "release", "upload", "pack-latest", str(release.archive),
                     "-R", "MarkZamore/" + release.repo)
        rows = single.assets(release.repo)
    if upload or name in rows:
        cards.require(rows[name]["digest"] == "sha256:" + descriptor["sha256"] and
                      rows[name]["size"] == descriptor["sizeBytes"], "Remote library differs")


def retry(action):
    for attempt in range(4):
        try:
            return action()
        except previews.RETRY + (http.client.HTTPException, zipfile.BadZipFile) as error:
            if attempt == 3:
                raise
            print("Retrying:", error, flush=True)
            time.sleep(2 ** attempt)


def group(releases, action):
    errors = []
    with ThreadPoolExecutor(max_workers=3) as pool:
        jobs = [(item, pool.submit(retry, lambda item=item: action(item))) for item in releases]
        for item, job in jobs:
            try:
                job.result()
            except Exception as error:
                errors.append(f"{item.key}: {error}")
    if errors:
        raise RuntimeError("\n".join(errors))


def apply(releases, publish):
    pins = {item.key: sha(item.raw) for item in releases}
    cards.require(len(pins) == len(releases) > 0, "Empty batch or duplicate repository")
    group(releases, check)
    print(f"Checked {len(pins)} baselines and candidate inventories", flush=True)
    if not publish:
        return
    group(releases, lambda item: check(item, upload=True))
    try:
        group(releases, lambda item: single.switch(item.repo, item.raw, item.previous, item.entry))
    except Exception:
        # Some renames may already be public, even if their responses were lost.
        # Reconcile what is actually live and retain every backup for the retry.
        previews.synchronize(True)
        raise
    previews.synchronize(True, pins=pins)
    revision, catalog = retry(previews.snapshot)
    cards.require(pins.items() <= catalog["previewHashes"].items(), "Preview hashes changed")
    entries = {cards.source_key(entry): entry for entry in catalog["packs"]}
    group(releases, lambda item: print(cards.inspect(entries[item.key], pins), flush=True))
    cards.require(retry(previews.snapshot)[0] == revision, "Catalog changed during audit")
    group(releases, lambda item: single.cleanup(item.repo, item.previous, pins[item.key]))
    print(f"Verified and finalized {len(pins)} presentations", flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("root", type=Path)
    parser.add_argument("--publish", action="store_true")
    args = parser.parse_args()
    _, catalog = retry(previews.snapshot)
    folders = sorted(p for p in args.root.iterdir() if p.is_dir() and
                     ((p / "manifest.json").exists() or (p / "out").exists()))
    apply([prepare(folder, catalog) for folder in folders], args.publish)


if __name__ == "__main__":
    main()
