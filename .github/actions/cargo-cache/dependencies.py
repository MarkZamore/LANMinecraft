"""Copy only Cargo registry outputs between an isolated cache and a Windows target."""
import json
import os
from pathlib import Path
import re
import shutil
import stat
import subprocess
import sys
import tomllib

TARGET = "x86_64-pc-windows-msvc"
CRATES_IO = "registry+https://github.com/rust-lang/crates.io-index"
PACKAGE = re.compile(r"([\w-]+)-[0-9a-f]{16}")
LIBRARY = re.compile(r"(\w+)-[0-9a-f]{16}\.(?:rlib|rmeta|dll(?:\.lib|\.exp)?|d|lib)")


def names(rust):
    locked = tomllib.loads((rust / "Cargo.lock").read_text(encoding="utf8"))["package"]
    registry = {p["name"] for p in locked if p.get("source") == CRATES_IO and p.get("checksum")}
    other = {p["name"] for p in locked if p.get("source") != CRATES_IO}
    # Bin/lib names can differ from the package name (e.g. LANMinecraft).
    metadata = json.loads(subprocess.check_output(
        ["cargo", "metadata", "--offline", "--locked", "--no-deps", "--format-version", "1"],
        cwd=rust,
    ))
    local = {t["name"] for p in metadata["packages"] for t in p["targets"]} | other

    def artifacts(packages):
        return {prefix + name.lower().replace("-", "_") for name in packages for prefix in ("", "lib")}

    return registry - other, artifacts(registry) - artifacts(local)


def outputs(base, profile, packages, libraries):
    for folder in (base / profile, base / TARGET / profile):
        for kind in (".fingerprint", "build", "deps"):
            for item in (folder / kind).glob("*"):
                if kind == "deps":
                    match = LIBRARY.fullmatch(item.name)
                    if match and match[1].lower() in libraries and item.is_file():
                        yield item
                else:
                    match = PACKAGE.fullmatch(item.name)
                    if match and match[1] in packages and item.is_dir():
                        yield item


def reject_links(path):
    # A directory junction inside a build-script output must never pull
    # external files into the archive. Reject it before descending.
    info = path.lstat()
    if stat.S_ISLNK(info.st_mode) or getattr(info, "st_file_attributes", 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT:
        raise ValueError(f"Unexpected link in cache input: {path}")
    if stat.S_ISDIR(info.st_mode):
        for child in path.iterdir():
            reject_links(child)


def copy_filtered(source, destination, profile, rust):
    # Both the hit and miss paths start in fresh runner directories. Do not
    # publish old staged files or overwrite anything already built in this job.
    if os.path.lexists(destination) and (destination.is_symlink() or any(destination.iterdir())):
        raise ValueError(f"Cache destination is not empty: {destination}")
    reject_links(source)
    if destination.exists():
        reject_links(destination)
    items = list(outputs(source, profile, *names(rust)))
    for item in items:
        dest = destination / item.relative_to(source)
        dest.parent.mkdir(parents=True, exist_ok=True)
        if item.is_dir():
            shutil.copytree(item, dest)
        else:
            shutil.copy2(item, dest)
    print(f"Copied {len(items)} {profile} registry outputs")


if __name__ == "__main__":
    mode = os.environ["CACHE_PROFILE"]
    profile = {"checks": "debug", "release": "release"}[mode]
    target = Path(os.environ["CACHE_TARGET"])
    stage = Path(os.environ["RUNNER_TEMP"]) / f"registry-deps-{mode}"
    rust = Path(os.environ["GITHUB_WORKSPACE"]) / "Rust"
    source, destination = {"save": (target, stage), "restore": (stage, target)}[sys.argv[1]]
    copy_filtered(source, destination, profile, rust)
