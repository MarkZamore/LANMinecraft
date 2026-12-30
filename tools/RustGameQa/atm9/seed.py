"""Validate the pinned ATM9 Modified recipe. --seed copies its six verified objects."""
from __future__ import annotations

import argparse
import base64
import ctypes
from ctypes import wintypes
import hashlib
import json
import msvcrt
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile

import win32con
import win32file

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from play_matrix import MC, PROJECT, RUNTIME, MATRIX, GIB, digest, identity, plain, require

PACK = "All the Mods 9 Modified"
PIN = "eaf055d2e0c88bf0acf96ca681eedc54524921365cef2b23f5e70e74305bba0b"
RECIPE = "87c6b4bdd07eff0a3eaba19215ba2de78f1bed0916ddaedf9cb30afdfa2e26b0"
SIZE = 2_960_751_580
MARKER = RUNTIME / "atm9-qa.json"
CACHE = MC / "Launcher/LocalAI"


def recipe():
    pin = json.loads(plain(MATRIX).read_text("utf-8-sig"))["minecraft-6"]
    require(pin["name"] == PACK and pin["manifest"] == PIN, "Unrecognized matrix revision")
    raw = plain(PROJECT / "LocalSources" / PACK / "launcher/ollama-recipe.json").read_bytes()
    require(hashlib.sha256(raw).hexdigest() == RECIPE, "Different recipe")
    data = json.loads(raw)
    runtime, model = data["runtime"], data["model"]
    raw = base64.b64decode(model["manifestBase64"], validate=True)
    require(hashlib.sha256(raw).hexdigest() == model["manifestSha256"], "Wrong model manifest")
    manifest = json.loads(raw)
    archive = runtime["sha256"]
    files = {f"downloads/{archive}.zip": runtime["sizeBytes"]}
    for item in [manifest["config"], *manifest["layers"]]:
        sha = item["digest"].removeprefix("sha256:")
        files[f"models/blobs/sha256-{sha}"] = item["size"]
    require(len(files) == 6 and sum(files.values()) == SIZE, "Different layer inventory")
    marker = json.dumps(dict(packManifest=PIN, recipe=RECIPE, files=files),
                        sort_keys=True, separators=(",", ":")).encode("ascii")
    return files, marker


def attributes(path):
    s = path.lstat()
    return s.st_dev, s.st_ino, s.st_size, s.st_birthtime_ns, s.st_mtime_ns, s.st_atime_ns


def copy_verified(source, dest, size, sha):
    # Identical no-atime policy to lm-packs::ai::cache_qa::verified_copy.
    # FILE_WRITE_ATTRIBUTES is used only for SetFileTime(-1) on this handle.
    before = attributes(plain(source))
    require(before[2] == size and source.is_file(), "Wrong source size or type")
    handle = win32file.CreateFile(str(source), win32con.GENERIC_READ | 0x100,
                                  win32con.FILE_SHARE_READ, None, win32con.OPEN_EXISTING,
                                  0x00200000, None)  # FILE_FLAG_OPEN_REPARSE_POINT
    try:
        info = win32file.GetFileInformationByHandle(handle)
        require(not info[0] & win32con.FILE_ATTRIBUTE_REPARSE_POINT, "Source redirect")
        stamp = wintypes.FILETIME(0xffffffff, 0xffffffff)
        api = ctypes.WinDLL("kernel32", use_last_error=True).SetFileTime
        api.argtypes = [wintypes.HANDLE] + [ctypes.POINTER(wintypes.FILETIME)] * 3
        api.restype = wintypes.BOOL
        if not api(int(handle), None, ctypes.byref(stamp), None):
            raise ctypes.WinError(ctypes.get_last_error())
        fd = msvcrt.open_osfhandle(int(handle), os.O_BINARY | os.O_RDONLY)
        handle.Detach()
    finally:
        handle.Close()
    with os.fdopen(fd, "rb") as stream:
        require(hashlib.file_digest(stream, "sha256").hexdigest() == sha, "Wrong source SHA")
        stream.seek(0)
        with dest.open("xb") as output:
            shutil.copyfileobj(stream, output, 1 << 20)
    require(attributes(source) == before, "Source metadata changed")
    require(dest.stat().st_size == size and digest(dest) == sha, "Wrong copy")


def seed(files, marker):
    identity()
    audit = subprocess.check_output([sys.executable, "-B", "tools/workspace_storage.py", "--check"],
                                    cwd=PROJECT)
    report = json.loads(audit)
    require(report["complete"] and report["within_budget"] and report["unique_gib"] < 35
            and shutil.disk_usage(RUNTIME).free > 10 * GIB, "Not enough free space")
    for target in [CACHE, MARKER, MC / "Personal/Home/.ollama",
                   MC / "Personal/Home/AppData/Local/Verity", MC / "Packs" / PACK,
                   MC / "Personal/Instances" / PACK, MC / "Worlds" / PACK]:
        plain(target.parent)
        require(not os.path.lexists(target), "Already populated QA target")
    source = plain(PROJECT / "Minecraft/Launcher/LocalAI")
    with tempfile.TemporaryDirectory(prefix="atm9-", dir=RUNTIME) as tmp:
        stage = plain(Path(tmp))
        require(stage.parent == RUNTIME, "Unexpected staging root")
        root = stage / "LocalAI"
        for key, size in files.items():
            sha = Path(key).stem.removeprefix("sha256-")
            dest = root / key
            dest.parent.mkdir(exist_ok=True, parents=True)
            plain(dest.parent)
            copy_verified(source / key, dest, size, sha)
        receipt = stage / "atm9-qa.json"
        receipt.write_bytes(marker)
        root.rename(CACHE)
        try:
            receipt.rename(MARKER)
        except OSError:
            plain(CACHE).rename(root)
            raise
    print("Seeded the isolated LocalAI cache.")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--seed", action="store_true", help="Populate the registered runtime fixture")
    args = parser.parse_args()
    files, marker = recipe()
    print(f"{len(files)} pinned objects, {SIZE} bytes. Marker SHA256 {hashlib.sha256(marker).hexdigest()}")
    if args.seed:
        seed(files, marker)
