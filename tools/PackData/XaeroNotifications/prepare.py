"""Plan a narrowly scoped release using SHA-verified launcher and library archives."""
from pathlib import Path
import json
import subprocess
import sys

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent / "ExperimentalWarnings"))
from publish import encoded, update_locks, repin_rows
from stage_update import checked_payload, stage, JVM, OWNED, fingerprint

ART = "config/lanminecraft/xaero-notifications.jar"


def prepare(root, cache, jar, mode, output):
    def read(path):
        return subprocess.check_output(["git", "-C", root, "show", "HEAD:" + path])
    paths = set(subprocess.check_output(["git", "-C", root, "ls-tree", "-r", "--name-only", "HEAD"]).decode().splitlines())
    manifest = json.loads((cache / "base.json").read_bytes())
    originals = {row["path"]: {k: row[k] for k in ("sizeBytes", "sha256")} for row in manifest["files"]}
    if ART in originals or not set(mode.split(",")) <= {"minimap", "world-map", "legacy-minimap", "legacy-world-map"}:
        raise ValueError(mode)
    runtime, downloads = {}, {}
    for asset in [*manifest["assets"], manifest["library"]]:
        if "covers" in asset and not {JVM, OWNED}.intersection(asset["covers"]):
            continue
        raw = (cache / asset["name"]).read_bytes()
        downloads[asset["name"]] = raw
        if "covers" in asset:
            runtime.update(checked_payload(asset, raw, originals))
    policy_path = "tools/experimental-warnings/policy.json"
    policy = json.loads(read(policy_path))
    sources = policy["sources"]
    recipe = json.loads(read("tools/overlay.json")) if "tools/overlay.json" in paths else None
    cf = recipe is not None and "authorArchiveSha256" in recipe
    def ownership(raw):
        claims = raw.decode("utf-8-sig").splitlines()
        if "config/**" in claims or "config/lanminecraft/**" in claims:
            return raw
        if cf:
            return ("\n".join(sorted(set(claims + [ART]))) + "\n").encode()
        return raw.rstrip(b"\r\n") + b"\n" + ART.encode() + b"\n"
    jvm = runtime[JVM]
    nl = b"\r\n" if b"\r\n" in jvm else b"\n"
    selector = f"-javaagent:{ART}={mode}".encode()
    replacements = {ART: jar.read_bytes(), JVM: jvm.rstrip(b"\r\n") + nl + selector + nl,
                    OWNED: ownership(runtime[OWNED])}
    row = {"path": ART, **fingerprint(replacements[ART])}
    artifact = ART
    if cf:
        recipe.setdefault("supportFiles", []).append(row)
    elif recipe is not None:
        if recipe["packId"] != "attack-on-titan":
            raise ValueError("Unknown overlay")
        artifact = "tools/overlay/" + ART
        recipe["operations"].append(dict(row, operation="add", source=artifact,
                                         reason="Disable Xaero update prompts using the native preference."))
    patches = {artifact: replacements[ART]}
    for filename in ("XaeroNotifications.java", "build.py"):
        patches["tools/xaero-notifications/" + filename] = (HERE / filename).read_bytes().replace(b"\r\n", b"\n")
    pins = {}
    for name in (JVM, OWNED):
        path = sources.get(name, name)
        old = read(path)
        new = replacements[name]
        if old != runtime[name]:
            if name != OWNED or not cf or not set(old.splitlines()) <= set(runtime[name].splitlines()):
                raise ValueError("Unexpected source divergence " + path)
            new = ownership(old)
            pins[name] = fingerprint(new)
        if old != new:
            patches[path] = new
        policy["files"][name] = fingerprint(replacements[name])
        if name in policy.get("sourceFiles", {}) or name in pins:
            policy.setdefault("sourceFiles", {})[name] = fingerprint(new)
    patches[policy_path] = encoded(policy)
    if recipe is not None:
        repin_rows(recipe, {**replacements, **patches})
        patches["tools/overlay.json"] = encoded(recipe)
    update_locks(dict(repo=root.name.replace(" ", "-"), manifest=manifest), paths, originals,
                 replacements, patches, recipe, cf, pins, ART, "Xaero update notification", read)
    if cf and "tools/overlay-receipt.json" in paths:
        def canonical(doc):
            return (json.dumps(doc, ensure_ascii=False, sort_keys=True, indent=2) + "\n").encode()
        receipt = json.loads(read("tools/overlay-receipt.json"))
        intake = json.loads(read("tools/upstream-lock.json"))
        intake["overlay"] = receipt
        inventory = read("library/loaded-mods.json")
        old_hash = fingerprint(canonical(intake))["sha256"]
        if json.loads(inventory)["upstreamLockSha256"] != old_hash:
            raise ValueError("Stale overlay receipt")
        receipt.update(additions=recipe["additions"], ownership=fingerprint(replacements[OWNED]),
                       supportFiles=recipe["supportFiles"], recipeSha256=fingerprint(patches["tools/overlay.json"])["sha256"])
        patches["tools/overlay-receipt.json"] = canonical(receipt)
        patches["library/loaded-mods.json"] = inventory.replace(old_hash.encode(), fingerprint(canonical(intake))["sha256"].encode())
    stage(manifest, downloads, replacements, "0"*40, output / "dry", artifact=ART)
    for name, raw in patches.items():
        p = output / "source" / name
        p.parent.mkdir(exist_ok=True, parents=True)
        p.write_bytes(raw)
    return patches, downloads, replacements
