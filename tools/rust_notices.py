"""Prepare or verify the two data-only entries of launcher resource 302."""
from __future__ import annotations

import argparse
import hashlib
import io
import json
from pathlib import Path
import subprocess
import zipfile

ROOT = Path(__file__).resolve().parents[1] / "Rust"
OUTPUT = ROOT / "build" / "third-party.zip"
STD = "COPYRIGHT-library.html"
NOTICES = "DEPENDENCIES.txt"
VERSION = "rustc 1.99.1 "


def invoke(*args: str) -> str:
    return subprocess.check_output(args, cwd=ROOT, encoding="utf8").strip()


def collect() -> bytes:
    metadata = json.loads(invoke("cargo", "metadata", "--locked", "--offline", "--all-features",
                                 "--format-version", "1", "--filter-platform", "x86_64-pc-windows-msvc"))
    toolchain = invoke("rustc", "--version")
    if not toolchain.startswith(VERSION):
        raise ValueError("Review standard library notices for the new toolchain")
    lines = ["LANMinecraft", toolchain, "Third-party packages for Windows x64, including build and test tools.", ""]
    texts: dict[str, list[str]] = {}
    for pkg in sorted(metadata["packages"], key=lambda p: (p["name"], p["version"])):
        if pkg["source"] is None and pkg["id"] in metadata["workspace_members"]:
            continue
        if pkg["source"] != "registry+https://github.com/rust-lang/crates.io-index" or not pkg["license"]:
            raise ValueError(f"Review source and license for {pkg['name']}")
        label = f"{pkg['name']} {pkg['version']}"
        files = sorted(p for p in Path(pkg["manifest_path"]).parent.iterdir()
                       if p.is_file() and p.name.lower().startswith(
                           ("licen", "copying", "notice", "copyright", "third-party", "authors")))
        # yasna 0.5.2 omits both files from the archive. Its published
        # .cargo_vcs_info.json points to qnighy/yasna.rs@b7e65f9a4c317494cce2d18ea02b3d6eaaea7985.
        if label == "yasna 0.5.2" and not files:
            files = [ROOT.parent / "tools/notices/yasna-0.5.2/LICENSE-MIT"]
        if not files:
            raise ValueError(f"Missing notices for {label}")
        lines.append(f"{label}   {pkg['license']}")
        for path in files:
            content = path.read_text(encoding="utf-8-sig")
            if not content.strip() or "\0" in content:
                raise ValueError(f"Invalid notice for {label}")
            texts.setdefault(content, []).append(f"{label} / {path.name}")
    for content, labels in texts.items():
        lines.extend(["", "=" * 75, *labels, "", content])
    return "\n".join(lines).encode()


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--write", action="store_true")
    args = parser.parse_args()
    crates = collect()
    library = Path(invoke("rustc", "--print", "sysroot")) / "share/doc/rust" / STD
    if args.write:
        stream = io.BytesIO()
        with zipfile.ZipFile(stream, "w") as archive:
            for name, data in ((NOTICES, crates), (STD, library.read_bytes())):
                info = zipfile.ZipInfo(name)
                info.create_system = 0
                archive.writestr(info, data, compress_type=zipfile.ZIP_DEFLATED, compresslevel=9)
        OUTPUT.write_bytes(stream.getvalue())
    with zipfile.ZipFile(OUTPUT) as archive:
        if archive.namelist() != [NOTICES, STD] or archive.read(NOTICES) != crates:
            raise ValueError("Stale notices. Review the dependency change and regenerate.")
        rust = archive.read(STD)
        if library.exists() and rust != library.read_bytes():
            raise ValueError("Standard library notices changed")
        if hashlib.sha256(rust).hexdigest() != LIBRARY_DIGEST:
            raise ValueError("Unknown Rust library notices")
    print(f"{len(crates)} + {len(rust)} bytes, packed {OUTPUT.stat().st_size}, "
          f"SHA256 {hashlib.sha256(OUTPUT.read_bytes()).hexdigest()}")


LIBRARY_DIGEST = "5647be074c8edf7339fd863055923a8fc80bc5610a8d4661ec3b767b9d392c27"
if __name__ == "__main__":
    main()
