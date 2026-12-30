"""Run the pinned two-pass world test serially on an owned Windows fixture."""
from __future__ import annotations

import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import stat
import subprocess
import sys
import time
import uuid

import win32api
import win32con
import win32job


PROJECT = Path(__file__).resolve().parents[2]
RUN = PROJECT / "artifacts/agent-runs/rust-migration"
RUNTIME = RUN / "runtime"
MC = RUNTIME / "Игра QA/Minecraft"
TARGET = RUN / "target/x86_64-pc-windows-msvc"
MATRIX = PROJECT / "Program/Docs/RustMigration/PACK-MATRIX-SHA256.json"
GIB = 1 << 30
TEST = "process::local_test::offline_game_window"
AGENTS = {
    "minecraft-8": "btw", "minecraft-24": "forge112", "minecraft-14": "forge165",
    "minecraft-12": "forge118", "minecraft-18": "forge118",
}


def require(ok, message):
    if not ok:
        raise RuntimeError(message)


def plain(path):
    require(path.is_relative_to(PROJECT) and path.is_absolute(), "Outside project")
    for item in [path, *path.parents]:
        require(not item.lstat().st_file_attributes & stat.FILE_ATTRIBUTE_REPARSE_POINT,
                "Unexpected link in fixture")
    require(path.resolve(strict=True) == path, "Unexpected path")
    return path


def identity():
    require(json.loads(plain(RUN / "RUN.json").read_text("utf-8-sig"))["owner"]
            == "Codex LANMinecraft Rust", "Unexpected owner")
    require(plain(MC.parent / ".runtime-qa").read_bytes() == b"lm-runtime-qa",
            "Expected the reusable synthetic installation")
    plain(MC)


def check_budget(pin, atm9, heap):
    for _ in range(3):
        result = subprocess.run(
            [sys.executable, "-B", "tools/workspace_storage.py", "--check"],
            cwd=PROJECT, stdout=subprocess.PIPE, check=False,
        )
        if result.returncode != 2:
            result.check_returncode()
            break
        time.sleep(2)
    report = json.loads(result.stdout)
    require(report["within_budget"] and report["complete"], "Incomplete disk audit")
    require(report["unique_gib"] < (40 if atm9 else 35), "Insufficient workspace headroom")
    usage = 0
    for root, dirs, files in RUNTIME.walk(on_error=raise_error):
        dirs[:] = [d for d in dirs if not (root / d).is_junction()]
        for name in files:
            usage += (root / name).lstat().st_size
    reserve = pin["bytes"] + (4 * GIB if atm9 else 3 * GIB // 2)
    require(usage + reserve < (22 if atm9 else 18) * GIB
            and shutil.disk_usage(RUNTIME).free > reserve + GIB,
            "Insufficient runtime headroom")
    minimum = heap + (5 if atm9 else 2)
    require(win32api.GlobalMemoryStatusEx()["AvailPhys"] >= minimum * GIB,
            f"Expected at least {minimum} GiB of available RAM")
    if atm9:
        plain(RUNTIME / "atm9-qa.json")
    return report["unique_gib"]


def raise_error(exc):
    raise exc


def digest(path):
    with plain(path).open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def launch(test, key, cap, log, atm9, heap):
    import win32process

    env = {k: v for k, v in os.environ.items() if not k.upper().startswith("LM_RUNTIME_")
           and k.upper() not in {"JAVA_TOOL_OPTIONS", "_JAVA_OPTIONS", "JDK_JAVA_OPTIONS"}}
    env.update(LM_RUNTIME_RUN_GAME="1", LM_RUNTIME_REUSE="1", LM_RUNTIME_WORLD="1",
               LM_RUNTIME_MATRIX_HEAP=str(heap),
               LM_RUNTIME_MATRIX=key, LM_RUNTIME_MATRIX_MAX_DOWNLOAD_MIB=str(cap),
               LM_RUNTIME_REFERENCE_SHARED=str(plain(PROJECT / "Minecraft/Launcher/Shared")))
    if key in AGENTS:
        env["LM_RUNTIME_QA_AGENT"] = AGENTS[key]
    if atm9:
        env["LM_RUNTIME_ATM9"] = "1"
    # A private job owns only the wrapper and its descendants. Release the
    # wrapper's stdin gate after assigning it so that no JVM can escape on timeout.
    job = win32job.CreateJobObject(None, "Local\\LANMinecraft-Qa-" + uuid.uuid4().hex)
    try:
        kind = win32job.JobObjectExtendedLimitInformation
        limits = win32job.QueryInformationJobObject(job, kind)
        limits["BasicLimitInformation"]["LimitFlags"] |= win32job.JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
        win32job.SetInformationJobObject(job, kind, limits)
        gate = ("import subprocess,sys; "
                "sys.exit(subprocess.call(sys.argv[1:],stdin=subprocess.DEVNULL) "
                "if sys.stdin.buffer.read(1)==b'1' else 125)")
        cmd = [sys.executable, "-I", "-B", "-c", gate, str(test), "--exact", TEST,
               "--ignored", "--nocapture"]
        with log.open("xb") as output:
            child = subprocess.Popen(cmd, cwd=PROJECT / "Rust/crates/runtime", env=env,
                                     stdin=subprocess.PIPE, stdout=output, stderr=subprocess.STDOUT,
                                     creationflags=win32process.CREATE_NO_WINDOW)
            try:
                handle = win32api.OpenProcess(win32con.PROCESS_SET_QUOTA | win32con.PROCESS_TERMINATE,
                                              False, child.pid)
                try:
                    win32job.AssignProcessToJobObject(job, handle)
                finally:
                    handle.Close()
                child.stdin.write(b"1")
                child.stdin.close()
                deadline = time.monotonic() + 1800
                while child.poll() is None:
                    require(time.monotonic() < deadline and log.stat().st_size < 8 << 20,
                            "Time or output limit exceeded")
                    try:
                        child.wait(timeout=3)
                    except subprocess.TimeoutExpired:
                        pass
                return child.returncode
            finally:
                if child.poll() is None:
                    child.kill()
                    child.wait(timeout=10)
    finally:
        job.Close()


def verify(data, key, pin):
    require("test result: ok. 1 passed; 0 failed" in data, "Missing test result")
    expected = f"{key} {pin['name']} {pin['revision']} pack hash {pin['hash']}"
    require(expected in data, "No matching revision and pack hash")
    worlds = [json.loads(row[9:]) for row in data.splitlines() if row.startswith("WORLD_QA ")]
    require([r["pass"] for r in worlds] == [1, 2], "Expected two saves")
    require(worlds[1]["ticks"] > worlds[0]["ticks"] > 0
            and all(w["durationMs"] > 0 for w in worlds), "No progress in the same world")
    require(worlds[0]["world"] == worlds[1]["world"]
            and worlds[0]["sha256"] != worlds[1]["sha256"]
            and all(re.fullmatch("[0-9a-f]{64}", r["sha256"]) for r in worlds),
            "Invalid world evidence")
    return worlds


def shutdown_signals(instance):
    # A zero exit code is possible even after a server exception. Record the
    # signal separately so the stored evidence doesn't silently hide it.
    markers = ("Uncaught exception in server thread", "Encountered an unexpected exception",
               "Failed to save chunk", "Failed to save player", "Exception stopping the server",
               "Exception in server tick loop", "Saving players", "Saving worlds")
    found = []
    for path in sorted(plain(instance / "logs").glob("launcher-console*.log")):
        require(plain(path).stat().st_size <= 64 << 20, "Log needs individual review")
        content = path.read_bytes()
        found.append({mark: content.count(mark.encode()) for mark in markers if mark.encode() in content})
    return found


def owned_targets(targets):
    identity()
    require(not os.path.lexists(targets[1] / "saves"), "Instance still owns saves")
    for path, parent in zip(targets, [MC / "Packs", MC / "Personal/Instances"], strict=True):
        require(plain(path).parent == parent and path.name == targets[0].name,
                "Unexpected cleanup target")
        for root, dirs, files in path.walk(on_error=raise_error):
            for name in dirs + files:
                attr = (root / name).lstat().st_file_attributes
                require(not attr & stat.FILE_ATTRIBUTE_REPARSE_POINT and name.lower() != ".git",
                        "Refusing a linked or repository-backed tree")


def reuse_staged(key, pin, targets, world, prior):
    """Reuse an owned installation that failed after verification, before the first save."""
    require(re.fullmatch(re.escape(key) + r"-[0-9]{18,20}[.]log", prior), "Unexpected retry log")
    log = plain(RUNTIME / prior)
    require(log.stat().st_size < 8 << 20, "Inspect the earlier test manually")
    text = log.read_text("utf-8", errors="replace")
    require(f"{key} {pin['name']} {pin['revision']} pack hash {pin['hash']}" in text
            and "test result: FAILED. 0 passed; 1 failed" in text
            and "WORLD_QA " not in text, "Not a verified pre-save failure")
    owned_targets(targets)
    plain(targets[0] / ".portable-pack-sync.json")
    plain(targets[1] / ".portable-instance.json")
    plain(world.parent)
    directories = list(targets)
    if os.path.lexists(world):
        require(not any(plain(world).iterdir()), "The prior run left a world")
        directories.append(world)
    for directory in directories:
        require(log.stat().st_birthtime_ns <= directory.stat().st_birthtime_ns <= log.stat().st_mtime_ns,
                "Earlier run does not own this directory")


def clean_current(targets):
    owned_targets(targets)
    for path in targets[::-1]:
        shutil.rmtree(plain(path))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("keys", nargs="+", help="One or more pinned minecraft-N IDs")
    parser.add_argument("--binary", required=True, help="Filename directly under the profile's deps")
    parser.add_argument("--release", action="store_true", help="Use the optimized test runner")
    parser.add_argument("--sha256", required=True)
    parser.add_argument("--max-download-mib", default=256, type=int)
    parser.add_argument("--atm9", action="store_true", help="Use the verified private AI cache for minecraft-6")
    parser.add_argument("--heap-gib", type=int, choices=(4, 6, 8),
                        help="Test JVM memory ceiling, defaults to 4 GiB or 8 with --atm9")
    parser.add_argument("--run", action="store_true", help="Start the actual isolated games")
    parser.add_argument("--reuse-staged", metavar="LOG", help="Previous verified pre-save failure log name")
    args = parser.parse_args()
    identity()
    require(re.fullmatch("lm_runtime-[a-f0-9]{16}[.]exe", args.binary), "Unexpected test binary")
    profile = "release" if args.release else "debug"
    test = TARGET / profile / "deps" / args.binary
    require(1 <= args.max_download_mib <= 1600, "Bad per-pack download limit")
    require(len(set(args.keys)) == len(args.keys), "Duplicate keys")
    require(not args.reuse_staged or len(args.keys) == 1 and not args.atm9,
            "Use one non-AI fixture for a staged retry")
    require(args.keys == ["minecraft-6"] if args.atm9 else "minecraft-6" not in args.keys,
            "The local AI variant requires a dedicated --atm9 invocation")
    heap = args.heap_gib or (8 if args.atm9 else 4)
    require(not args.atm9 or heap == 8, "Expected the pinned AI fixture's 8 GiB JVM minimum")
    pins = json.loads(plain(MATRIX).read_text("utf-8-sig"))
    require(all(k in pins and re.fullmatch("minecraft-[1-9][0-9]*", k) for k in args.keys),
            "Unknown pack ID")
    for key in args.keys:
        require(digest(test) == args.sha256.lower(), "Rebuilt test binary")
        pin = pins[key]
        name = pin["name"]
        require(re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9 _-]*", name), "Non-canonical fixture name")
        targets = MC / "Packs" / name, MC / "Personal/Instances" / name
        world = MC / "Worlds" / name
        if args.reuse_staged:
            reuse_staged(key, pin, targets, world, args.reuse_staged)
        else:
            for path in (*targets, world):
                plain(path.parent)
                require(not os.path.lexists(path), "Existing QA data requires separate review")
        usage = check_budget(pin, args.atm9, heap)
        print(f"{key} {name}, {usage} GiB, {pin['files']} files", flush=True)
        if not args.run:
            continue
        log = RUNTIME / f"{key}-{time.time_ns()}.log"
        start = time.monotonic()
        code = launch(test, key, args.max_download_mib, log, args.atm9, heap)
        require(code == 0, f"{key} failed with {code}, see {log.name}")
        data = log.read_text("utf-8", errors="replace")
        worlds = verify(data, key, pin)
        result = dict(id=key, name=name, sha256=args.sha256, revision=pin["revision"], profile=profile,
                      packHash=pin["hash"], seconds=round(time.monotonic() - start, 2),
                      heapGiB=heap, worlds=worlds, logSHA256=digest(log), shutdown=shutdown_signals(targets[1]))
        with log.with_suffix(".json").open("x", encoding="utf-8") as output:
            json.dump(result, output, ensure_ascii=False, indent=2)
        clean_current(targets)
        print(json.dumps(result, ensure_ascii=False), flush=True)
        log.unlink()


if __name__ == "__main__":
    main()
