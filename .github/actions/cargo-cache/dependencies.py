"""Cache compiled registry dependencies and verified crates.io downloads only."""
import errno
import hashlib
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
SPARSE = Path("registry/cache/index.crates.io-1949cf8c6b5b557f")
PACKAGE = re.compile(r"([\w-]+)-[0-9a-f]{16}")
LIBRARY = re.compile(r"(\w+)-[0-9a-f]{16}\.(?:rlib|rmeta|dll(?:\.lib|\.exp)?|d|lib)")


def archives(locked):
    for p in locked:
        if p.get("source") != CRATES_IO:
            continue
        if not (re.fullmatch(r"[a-zA-Z0-9_-]+", p["name"])
                and re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+[-+a-zA-Z0-9.]*", p["version"])
                and re.fullmatch(r"[0-9a-f]{64}", p.get("checksum", ""))):
            raise ValueError("Invalid registry entry in Cargo.lock")
        yield f"{p['name']}-{p['version']}.crate", p["checksum"]


def names(rust, locked):
    registry = {p["name"] for p in locked if p.get("source") == CRATES_IO}
    other = {p["name"] for p in locked if p.get("source") != CRATES_IO}
    # Bin/lib names can differ from the package name (e.g. LANMinecraft).
    metadata = json.loads(subprocess.check_output(
        ["cargo", "metadata", "--offline", "--locked", "--no-deps", "--format-version", "1"],
        cwd=rust,
    ))
    local = {t["name"] for p in metadata["packages"] for t in p["targets"]} | other

    def artifacts(packages):
        return {prefix + name.lower().replace("-", "_") for name in packages for prefix in ("", "lib")}

    packages = registry - other
    aliases = {"md5"} if "md-5" in packages else set()
    return packages, artifacts(packages | aliases) - artifacts(local)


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


def reject_links(path, recursive=True):
    # A directory junction inside a build-script output must never pull
    # external files into the archive. Reject it before descending.
    info = path.lstat()
    if stat.S_ISLNK(info.st_mode) or getattr(info, "st_file_attributes", 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT:
        raise ValueError(f"Unexpected link in cache input: {path}")
    if recursive and stat.S_ISDIR(info.st_mode):
        for child in path.iterdir():
            reject_links(child)


def copy_archives(home, stage, locked, restore):
    # Never enumerate Cargo home. Only visit the sparse crates.io cache path.
    registry = home / SPARSE
    for path in (home, home / "registry", home / "registry/cache", registry):
        if os.path.lexists(path):
            reject_links(path, recursive=False)
    incoming, outgoing = (stage / "crates", registry) if restore else (registry, stage / "crates")
    count = 0
    for name, expected in archives(locked):
        src, dst = incoming / name, outgoing / name
        if not os.path.lexists(src) or os.path.lexists(dst):
            continue
        reject_links(src, recursive=False)
        if not src.is_file():
            raise ValueError(f"Invalid crate file: {name}")
        data = src.read_bytes()
        if hashlib.sha256(data).hexdigest() != expected:
            raise ValueError(f"Archive checksum mismatch: {name}")
        outgoing.mkdir(parents=True, exist_ok=True)
        with dst.open("xb") as output:
            output.write(data)
        count += 1
    return count


def stage_file(src, dst):
    # Saving happens after the job finishes building. Link immutable files
    # only inside this disposable job and fall back across Windows volumes.
    try:
        os.link(src, dst)
    except OSError:
        with open(src, "rb") as reader, open(dst, "xb") as writer:
            shutil.copyfileobj(reader, writer)
        shutil.copystat(src, dst)


def copy_filtered(source, destination, profile, rust, home, restore):
    # Both the hit and miss paths start in fresh runner directories. Do not
    # publish old staged files or overwrite anything already built in this job.
    reject_links(source)
    if os.path.lexists(destination):
        reject_links(destination, recursive=False)
        if any(destination.iterdir()):
            raise ValueError(f"Cache destination is not empty: {destination}")
    locked = tomllib.loads((rust / "Cargo.lock").read_text(encoding="utf8"))["package"]
    count = copy_archives(home, source if restore else destination, locked, restore)
    items = list(outputs(source, profile, *names(rust, locked)))
    for item in items:
        dest = destination / item.relative_to(source)
        dest.parent.mkdir(parents=True, exist_ok=True)
        if restore:
            try:
                item.rename(dest)
                continue
            except OSError as exc:
                if exc.errno != errno.EXDEV:
                    raise
        copy = shutil.copy2 if restore else stage_file
        if item.is_dir():
            shutil.copytree(item, dest, copy_function=copy)
        else:
            copy(item, dest)
    print(f"Transferred {len(items)} {profile} registry outputs and {count} verified crates")


if __name__ == "__main__":
    mode = os.environ["CACHE_PROFILE"]
    profile = {"checks": "debug", "release": "release"}[mode]
    target = Path(os.environ["CACHE_TARGET"])
    stage = Path(os.environ["RUNNER_TEMP"]) / f"registry-deps-{mode}"
    rust = Path(os.environ["GITHUB_WORKSPACE"]) / "Rust"
    source, destination = {"save": (target, stage), "restore": (stage, target)}[sys.argv[1]]
    home = Path(os.environ.get("CARGO_HOME") or Path.home() / ".cargo")
    copy_filtered(source, destination, profile, rust, home, sys.argv[1] == "restore")
