"""Capture the unmodified 558 WPF measurement fixture and compare native renders."""

import argparse
import hashlib
import json
import math
import os
import platform
from pathlib import Path
import stat
import subprocess
import sys

from PIL import Image, ImageChops

REPO = Path(__file__).resolve().parents[2]
RUNS = REPO / "artifacts" / "agent-runs"
REFERENCE = "372cbd9d089d06115a3a694cadefa9b008fc080b"
FROZEN = Path(__file__).with_name("reference-558.json")
DEFAULT_TOOL = REPO / "tools/MeasureLayout/bin/Release/net10.0-windows/win-x64/MeasureLayout.dll"
SIZES = {"minimum": (804, 521), "initial": (820, 549), "maximized": (1424, 861)}
SCALES = (1, 1.25, 1.5, 2)
MODES = ("collapsed", "expanded", "library", "pack-detail", "pack-mods")
PROFILES = {
    "base": (MODES, []),
    "grouped": (MODES[2:], ["--library-only", "--six-packs", "--grouped-mods", "--playtime"]),
    "modules": (MODES[3:], ["--library-modules"]),
}


def require(condition, message):
    if not condition:
        raise ValueError(message)


def safe_run_dir(path):
    full = Path(os.path.abspath(path))
    relative = full.relative_to(RUNS)
    require(len(relative.parts) >= 2, "Use a subdirectory below artifacts/agent-runs/<task-id>.")
    cursor = REPO
    for part in full.relative_to(REPO).parts:
        cursor /= part
        if cursor.exists() or cursor.is_symlink():
            info = cursor.lstat()
            require(not stat.S_ISLNK(info.st_mode) and not (
                getattr(info, "st_file_attributes", 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT
            ), f"Link or reparse point refused: {cursor}")
    require((RUNS / relative.parts[0] / "RUN.json").is_file(), "Missing RUN.json for task.")
    return full


def read_json(file):
    return json.loads(file.read_text(encoding="utf-8-sig"))


def write_json(file, value):
    with file.open("x", encoding="utf-8", newline="\n") as out:
        json.dump(value, out, ensure_ascii=False, allow_nan=False, separators=(",", ":"))
        out.write("\n")


def sha(file):
    with file.open("rb") as source:
        return hashlib.file_digest(source, "sha256").hexdigest()


def cases(profile):
    for size, (width, height) in SIZES.items():
        for mode in PROFILES[profile][0]:
            for dpi in SCALES:
                name = f"{size}-{mode}-{dpi}x"
                yield name, (width, height, dpi)
                if mode == "expanded":
                    yield name + "-bottom", (width, height, dpi)


def compact_geometry(row):
    # Bounds are in DIPs relative to RootGrid. Keep fractional layout values.
    controls = {}
    for control in row["Controls"]:
        box = control["Bounds"]
        if box is not None and control["Visibility"] == "Visible" and box["Width"] and box["Height"]:
            controls[control["Name"]] = [box[key] for key in ("X", "Y", "Width", "Height")]
    margin = row["RootMargin"]
    return {
        "origin": [margin["Left"], margin["Top"]],
        "root": [row["RootWidth"], row["RootHeight"]],
        "columns": [c["ActualWidth"] for c in row["Columns"]],
        "controls": controls,
        "scroll": {s["Name"]: [s["ScrollableHeight"], s["ViewportHeight"], s["ExtentHeight"]]
                   for s in row["Scrolls"] if s["Name"] and s["ViewportHeight"]},
    }


def inspect_render(folder, profile):
    manifest = read_json(folder / "manifest.json")
    require(manifest["NativeControls"] and manifest["StartupHandlersRemoved"]
            and manifest["ProcessRenderMode"] == "SoftwareOnly"
            and manifest["DirtyRectanglesDisabled"], "Unexpected rendering configuration.")
    require(manifest["AssemblyVersion"].startswith("1.0.558+" + REFERENCE), "Expected release 558 and pinned revision.")
    rows = {r["id"]: r for r in read_json(folder / "summary.json")}
    require(set(rows) == {key for key, _ in cases(profile) if not key.endswith("-bottom")},
            "MeasureLayout summary is incomplete.")
    require({p.stem for p in folder.glob("*.png")} == {key for key, _ in cases(profile)},
            "Missing or unexpected screenshots.")
    frames = {}
    for name, (width, height, dpi) in cases(profile):
        row = rows[name.removesuffix("-bottom")]
        require((row["ClientWidth"], row["ClientHeight"], row["ActualRootDpiScale"])
                == (width, height, dpi), f"Wrong layout size or DPI: {name}")
        file = folder / (name + ".png")
        frame = {"dip": [width, height], "scale": dpi, "sha256": sha(file)}
        with Image.open(file) as image:
            require(image.size == (math.ceil(width * dpi), math.ceil(height * dpi)),
                    f"Incorrect pixel size: {name}")
            image.verify()
        if name.endswith("-bottom"):
            scroll = row["ScrolledBody"]
            require(scroll["Pinned"] and abs(scroll["VerticalOffset"] - scroll["ScrollableHeight"]) < 0.01,
                    f"Bottom not reached or Play moved: {name}")
            frame["bodyOffset"] = scroll["VerticalOffset"]
        else:
            frame["geometry"] = compact_geometry(row)
        frames[name] = frame
    return frames


def capture(args):
    out = safe_run_dir(args.output)
    require(not out.exists() or (args.resume and not (out / "baseline.json").exists()),
            f"Capture directory already exists: {out}")
    require(not os.getenv("LANMINECRAFT_BOOTSTRAP_CONTEXT"), "Do not run in a live launcher.")
    desktop = Path(os.environ["LANMINECRAFT_DESKTOP_TEST_COMPONENTS"])
    lock = REPO / "tools/desktop-components.lock.json"
    require(sha(desktop / "desktop-components.json") == sha(lock), "Wrong desktop test fixture.")
    subprocess.run(["git", "diff", "--exit-code", "--quiet", REFERENCE, "--", "Program",
                    ":(exclude)Program/Docs", "tools/MeasureLayout", "tools/desktop-components.lock.json"],
                   cwd=REPO, check=True)
    tool = args.tool.resolve(strict=True)
    agent = tool.with_name("LANMinecraft.dll")
    selected = ["base", *args.extra]
    report = {"schema": 1, "reference": REFERENCE, "workspace": subprocess.check_output(
        ["git", "rev-parse", "HEAD"], cwd=REPO, text=True).strip(),
        "host": platform.platform(), "renderer": "MeasureLayout/WPF/SoftwareOnly/offscreen",
        "inputs": {p.name: sha(p) for p in [tool, agent, lock, REPO / "Program/App.xaml",
                                         REPO / "Program/MainWindow.xaml", REPO / "Program/Changelog.md",
                                         *sorted((REPO / "Program/Assets/Fonts").glob("*.ttf"))]},
        "profiles": selected, "frames": {}}
    for profile in selected:
        budget = json.loads(subprocess.check_output(
            [sys.executable, "tools/workspace_storage.py", "--check"], cwd=REPO))
        require(budget["budget_bytes"] - budget["unique_bytes"] >= 1024 ** 3, "Less than 1 GiB headroom.")
        folder = safe_run_dir(out / profile)
        if not folder.exists():
            folder.mkdir(parents=True)
            subprocess.run([args.dotnet, tool, REPO, f"--output={folder}", *PROFILES[profile][1]],
                           check=True, cwd=REPO)
        else:
            hashes = {Path(f["Path"]).name: f["SHA256"].lower()
                      for f in read_json(folder / "manifest.json")["Hashes"]}
            for item in (tool, agent):
                require(hashes.get(item.name) == sha(item), f"Different executable: {item}")
        frames = inspect_render(folder, profile)
        report["frames"].update({profile + "/" + key: value for key, value in frames.items()})
        print(f"{profile}: {len(frames)} PNG verified", flush=True)
    write_json(out / "baseline.json", report)
    print(f"{len(report['frames'])} frames in {out}")


def check(folder, frozen=False):
    data = read_json(folder / "baseline.json")
    require(data["reference"] == REFERENCE and data["schema"] == 1, "Unsupported reference.")
    profiles = data["profiles"]
    require("base" in profiles and set(profiles) <= PROFILES.keys(), "Missing base or unknown profile.")
    expected = {profile + "/" + key: frame for profile in profiles
                for key, frame in inspect_render(folder / profile, profile).items()}
    require(expected == data["frames"], "Baseline hashes or geometry changed.")
    if frozen:
        pinned = read_json(FROZEN)
        mismatch = [key for key, value in expected.items() if pinned["frames"].get(key) != value]
        require(not mismatch, f"Frozen reference differs in {len(mismatch)} frames: {mismatch[:5]}")
    print(f"Checked {len(expected)} reference frames.")
    return expected


def pixel_delta(first, second):
    with Image.open(first) as original, Image.open(second) as candidate:
        if original.size != candidate.size:
            return {"sizeMismatch": [original.size, candidate.size]}
        # Count any RGBA difference, including alpha-only changes.
        diff = ImageChops.difference(original.convert("RGBA"), candidate.convert("RGBA"))
        red, green, blue, alpha = diff.split()
        largest = ImageChops.lighter(ImageChops.lighter(red, green), ImageChops.lighter(blue, alpha))
        pixels = original.width * original.height
        hist = largest.histogram()
        if hist[0] == pixels:
            return {}
        return {"changedPixels": pixels - hist[0], "totalPixels": pixels,
                "maxChannelDelta": largest.getextrema()[1],
                "meanMaxDelta": sum(i * n for i, n in enumerate(hist)) / pixels,
                "boundsPx": list(largest.getbbox())}


def compare(args, frames):
    candidate = safe_run_dir(args.candidate)
    output = safe_run_dir(args.report)
    require(candidate.resolve() != args.baseline.resolve(), "Use separate capture and candidate directories.")
    if args.profile:
        frames = {k: v for k, v in frames.items() if k.startswith(args.profile + "/")}
        require(frames, f"No such captured profile: {args.profile}")
    layouts = read_json(candidate / "geometry.json") if (candidate / "geometry.json").exists() else {}
    differences = {}
    for key, frame in frames.items():
        path = Path(key + ".png")
        other = candidate / path
        delta = pixel_delta(args.baseline / path, other) if other.is_file() else {"missingPng": True}
        if not args.pixels_only:
            kind = "geometry" if "geometry" in frame else "bodyOffset"
            if layouts.get(key) != frame[kind]:
                delta["layout"] = "different" if key in layouts else "missing"
        if delta:
            differences[key] = delta
    write_json(output, {"reference": REFERENCE, "baselineSha256": sha(args.baseline / "baseline.json"),
                        "checked": len(frames), "geometryChecked": not args.pixels_only,
                        "failed": len(differences), "differences": differences})
    print(f"{len(differences)} of {len(frames)} differed. {output}")
    return int(bool(differences))


def compare_dialogs(args):
    reference = safe_run_dir(args.baseline)
    candidate = safe_run_dir(args.candidate)
    require(reference != candidate, "Use different reference and candidate directories.")
    data = read_json(reference / "dialogs.json")
    require(data["version"].startswith("1.0.558+" + REFERENCE), "Expected dialogs from 558.")
    kinds = ("notice", "build", "world", "preset", "personal", "batch", "receive-pack", "receive-world")
    expected = {f"{kind}-{scale}x" for kind in kinds for scale in SCALES}
    differences = {}
    for item in data["results"]:
        name = item["id"]
        expected.remove(name)
        first = reference / f"{name}.png"
        second = candidate / f"{name}.png"
        require(sha(first) == item["sha256"].lower(), f"Changed dialog reference: {name}")
        require(item["scale"] in SCALES and item["Width"] == 568, f"Unexpected geometry: {name}")
        with Image.open(first) as image:
            require(image.size == tuple(math.ceil(item[k] * item["scale"]) for k in ("Width", "Height")),
                    f"Wrong pixel size: {name}")
        delta = pixel_delta(first, second) if second.is_file() else {"missingPng": True}
        if delta:
            differences[name] = delta
    require(not expected, f"Missing dialog references: {sorted(expected)}")
    count = len(data["results"])
    write_json(safe_run_dir(args.report), {"checked": count, "reference": REFERENCE,
        "baselineSha256": sha(reference / "dialogs.json"), "geometryChecked": False,
        "failed": len(differences), "differences": differences})
    print(f"{len(differences)} of {count} dialogs differed. {args.report}")
    return int(bool(differences))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="mode", required=True)
    run = commands.add_parser("capture")
    run.add_argument("output", type=Path)
    run.add_argument("--tool", type=Path, default=DEFAULT_TOOL)
    run.add_argument("--dotnet", default="dotnet")
    run.add_argument("--resume", action="store_true", help="Reuse completed profiles in an unfinished capture.")
    run.add_argument("--extra", nargs="*", choices=["grouped", "modules"], default=[])
    for command in ("check", "compare"):
        action = commands.add_parser(command)
        action.add_argument("baseline", type=Path)
        action.add_argument("--frozen", action="store_true", help="Also check hashes and geometry against reference-558.json.")
    action.add_argument("candidate", type=Path)
    action.add_argument("report", type=Path)
    action.add_argument("--pixels-only", action="store_true")
    action.add_argument("--profile", choices=PROFILES.keys())
    dialogs = commands.add_parser("dialogs")
    dialogs.add_argument("baseline", type=Path)
    dialogs.add_argument("candidate", type=Path)
    dialogs.add_argument("report", type=Path)
    args = parser.parse_args()
    if args.mode == "capture":
        capture(args)
    elif args.mode == "dialogs":
        return compare_dialogs(args)
    else:
        frames = check(safe_run_dir(args.baseline), args.frozen)
        if args.mode == "compare":
            return compare(args, frames)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
