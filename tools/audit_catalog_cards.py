"""Read the live GitHub catalog, manifests and cards without touching a local installation."""
import argparse
import hashlib
import io
import json
import re
import subprocess
import time
import tomllib
import urllib.request
import zipfile
from concurrent.futures import ThreadPoolExecutor

LIMIT = 8 * 1024 * 1024

# Rust/crates/packs/src/manifest.rs: Manifest::decode and features.
FEATURES = {
    "local-ai-native-v1", "local-ai-recipe-v1", "local-ai-blob-urls-v1",
    "curated-mod-list-v1", "launch-context-v1", "private-identity-asm-v1",
    "registry-player-skins-v1", "legacy-fabric-runtime-v1", "legacy-player-profiles-v1",
    "legacy-steam-v1", "minecraft-26-world-layout-v1", "runtime-library-sources-v1",
    "steam-native-publication-metadata-v1", "preserve-steam-world-settings-v1",
}


def validate_schema(m):
    schema = m.get("schemaVersion")
    require(type(schema) is int and schema in (1, 2), "Unsupported schemaVersion")
    if schema == 1:
        require("requiredLauncherFeatures" not in m, "schemaVersion 1 forbids requiredLauncherFeatures")
    else:
        features = m.get("requiredLauncherFeatures")
        require(isinstance(features, list) and features and
                all(isinstance(item, str) and item in FEATURES for item in features) and
                len(set(features)) == len(features), "Invalid requiredLauncherFeatures for schemaVersion 2")


def require(ok, message):
    if not ok:
        raise ValueError(message)


def api(path):
    return json.loads(subprocess.check_output(
        ["gh", "api", path, "-H", "Accept: application/vnd.github.raw+json",
         "-H", "Cache-Control: no-cache"], timeout=60))


def read_catalog():
    return api("repos/MarkZamore/LANMinecraft/contents/catalog.json?ref=pack-catalog")


def download(url):
    request = urllib.request.Request(f"{url}?audit={time.time_ns()}", headers={"Cache-Control": "no-cache"})
    with urllib.request.urlopen(request, timeout=60) as response:
        data = response.read(LIMIT + 1)
    require(len(data) <= LIMIT, "Oversized download")
    return data


def source_key(entry):
    parts = [entry["source"][key] for key in ("owner", "repo", "tag")]
    require(all(re.fullmatch(r"[\w.-]{1,100}", p, re.ASCII) and p not in {".", ".."}
                for p in parts), "Invalid source")
    return "/".join(parts)


def validate_card(entry, manifest, data):
    descriptor = manifest["library"]
    require(len(data) == descriptor["sizeBytes"] <= LIMIT and
            hashlib.sha256(data).hexdigest() == descriptor["sha256"], "Wrong library size or SHA256")
    with zipfile.ZipFile(io.BytesIO(data)) as archive:
        require(sorted(archive.namelist()) == ["library.json", "preview.jpg"] and
                all(info.file_size <= LIMIT for info in archive.infolist()), "Invalid ZIP entries")
        require(archive.read("preview.jpg").startswith((b"\xff\xd8", b"\x89PNG")), "Invalid preview")
        card = json.loads(archive.read("library.json"))
    require(card["schemaVersion"] == 1 and card["id"] and card["id"] in (entry["id"], entry.get("legacyId"))
            and card["name"].strip(), "Invalid library identity")
    paths = [entry["relativePath"], *entry.get("legacyRelativePaths", [])]
    # Match Rust crates/packs/src/catalog/card.rs for the historical rename.
    if entry["id"] == "terrafirma-rebirth" and entry["relativePath"] == "TerraFirma Rebirth 2":
        paths.append("TerraFirma Rebirth")
    require(card["relativePath"] in paths, "Unexpected card path")
    require(manifest["revision"] == descriptor["revision"] == card["revision"], "Stale card revision")
    require(card["minecraftVersion"] == manifest["minecraftVersion"] and
            card["loader"] == manifest["loader"]["type"], "Wrong game or loader")
    mods = card["mods"] + card.get("technicalMods", [])
    index = {row["id"]: row for row in mods}
    require(len(index) == len(mods) <= 10000, "Duplicate mod IDs or too many mods")
    for row in mods:
        require(row["id"].strip() and row["name"].strip(), "Blank mod ID or name")
        parent = row.get("parentId")
        depth = 1
        while parent is not None:
            depth += 1
            require(depth <= 16 and parent in index and not index[parent].get("isLibrary"),
                    "Invalid parent or cycle for " + row["id"])
            parent = index[parent].get("parentId")
    return card


def overlay_mods(base, manifest, path, digest):
    """Some releases add an independent Forge helper after recording the native list."""
    asset, = [a for a in manifest["assets"] if a["covers"] == [path]]
    require(re.fullmatch(r"[a-zA-Z0-9_.+-]+\.(jar|zip)", asset["name"]), "Invalid helper asset")
    data = download(base + asset["name"])
    require(len(data) == asset["sizeBytes"] and hashlib.sha256(data).hexdigest() == asset["sha256"],
            "Wrong overlay asset")
    if asset["kind"] == "zipRoot":
        with zipfile.ZipFile(io.BytesIO(data)) as archive:
            require(archive.namelist() == [path] and archive.getinfo(path).file_size <= LIMIT,
                    "Invalid overlay ZIP")
            data = archive.read(path)
    require(hashlib.sha256(data).hexdigest() == digest, "Wrong overlay JAR")
    with zipfile.ZipFile(io.BytesIO(data)) as jar:
        metadata = "META-INF/mods.toml"
        require(jar.getinfo(metadata).file_size <= LIMIT, "Oversized mod metadata")
        mods = tomllib.loads(jar.read(metadata).decode("utf-8-sig"))["mods"]
        return {row["modId"]: row["version"] for row in mods}


def check_presentation(card, policy):
    visible = {row["id"]: row for row in card["mods"]}
    hidden = {row["id"] for row in card["technicalMods"]}
    libraries = {key for key, row in visible.items() if row.get("isLibrary")}
    require(sorted(hidden) == sorted(policy["hiddenIds"]), "Wrong embedded components")
    require(sorted(libraries) == sorted(policy["libraryIds"]), "Wrong libraries")
    require(visible.keys() - libraries, "No visible mods")
    ids = sorted(hidden | visible.keys())
    require(hashlib.sha256("\n".join(ids).encode()).hexdigest() == policy["reviewedIdsSha256"],
            "Inventory changed since review")
    for row in visible.values():
        parent = row.get("parentId")
        require(parent is None or parent in visible and row["id"] not in libraries,
                "Hidden parent or nested library")
    for key, parent in policy.get("parents", {}).items():
        require(visible[key].get("parentId") == parent, "Wrong addon parent")
    for key, name in policy.get("names", {}).items():
        require(visible[key]["name"] == name, "Wrong display name")


def inspect(entry, hashes):
    key = source_key(entry)
    owner, repo, tag = key.split("/")
    base = f"https://github.com/{owner}/{repo}/releases/download/{tag}/"
    raw = download(base + "pack-manifest.json")
    require(hashlib.sha256(raw).hexdigest() == hashes[key], "Stale previewHashes")
    m = json.loads(raw)
    validate_schema(m)
    require(re.fullmatch("[0-9a-f]{40}", m["revision"]), "Invalid release revision")
    descriptor = m["library"]
    require(re.fullmatch(r"library-[a-f0-9]{64}\.zip", descriptor["name"]) and
            descriptor["name"] == f"library-{descriptor['sha256']}.zip", "Wrong ZIP name")
    card = validate_card(entry, m, download(base + descriptor["name"]))
    loaded = {mod["id"]: mod.get("version") for mod in card["mods"] + card.get("technicalMods", []) if mod.get("isLoadedMod", True)}
    jars = {f["path"]: f["sha256"] for f in m["files"]
            if f["path"].startswith("mods/") and f["path"].lower().endswith(".jar")}
    # Some older generators estimate memory from physical JARs including nested archives.
    # Do not mistake that count for the number of unique mod IDs.
    notes = []
    if m.get("modCount") != len(loaded):
        notes.append(f"manifest count {m.get('modCount')}")
    root = f"repos/{owner}/{repo}/contents/library"
    ref = "?ref=" + m["revision"]
    listing = api(root + ref)
    if any(f["name"] == "presentation.json" for f in listing):
        check_presentation(card, api(root + "/presentation.json" + ref))
    elif "technicalMods" in card:
        raise ValueError("Missing source presentation.json")
    if any(f["name"] == "loaded-mods.json" for f in listing):
        inventory = api(root + "/loaded-mods.json" + ref)
        actual = {mod["id"]: mod.get("version") for mod in inventory["mods"]}
        require(len(actual) == len(inventory["mods"]), "Duplicate ID in inventory")
        expected = inventory["sourceJars"]
        require(all(jars.get(path) == sha for path, sha in expected.items()), "Stale inventory JAR hashes")
        for path in sorted(jars.keys() - expected.keys()):
            extra = overlay_mods(base, m, path, jars[path])
            require(actual.keys().isdisjoint(extra), "Duplicate overlay mod ID")
            actual.update(extra)
            notes.append("verified " + path)
        require(actual == loaded, "Card IDs or versions differ from inventory and overlays")
        require(m["modCount"] == len(actual), "Incorrect manifest modCount")
    else:
        notes.append("no runtime inventory")
    return f"{key}: {m['revision'][:10]}, {len(loaded)} loaded IDs, {len(jars)} JARs" + "".join("; " + n for n in notes)


def audit():
    catalog = read_catalog()
    entries = catalog["packs"]
    keys = {source_key(entry) for entry in entries}
    require(catalog["schemaVersion"] == 1 and len(keys) == len(entries) <= 100 and
            keys == set(catalog["previewHashes"]), "Invalid preview key set")
    with ThreadPoolExecutor(max_workers=4) as pool:
        checks = [pool.submit(inspect, entry, catalog["previewHashes"]) for entry in entries]
        failures = []
        for entry, check in zip(entries, checks):
            try:
                print(check.result(), flush=True)
            except Exception as exc:
                failures.append(f"{source_key(entry)}: {exc}")
    require(not failures, "\n".join(failures))
    require(catalog == read_catalog(), "Catalog changed during audit")
    print(f"Verified {len(keys)} library cards")


def main():
    argparse.ArgumentParser(description=__doc__).parse_args()
    for attempt in range(3):
        try:
            audit()
            return
        except (OSError, ValueError, subprocess.SubprocessError, zipfile.BadZipFile) as exc:
            if attempt == 2:
                raise SystemExit(str(exc)) from exc
            print(f"Retrying with a fresh catalog: {exc}", flush=True)
            time.sleep(2 ** attempt)


if __name__ == "__main__":
    main()
