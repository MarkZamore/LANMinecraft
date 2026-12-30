"""Check one synthetic 26.3 fixture. Only --run permits a UIA Play invocation."""
from __future__ import annotations

import argparse
from datetime import datetime, timezone
import gzip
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

import psutil
import win32api

from isolated import Group, QAError, clock, require


HERE = Path(__file__).resolve().parent
PROJECT = HERE.parents[2]
RUN = PROJECT / "artifacts/agent-runs/rust-migration"
ROOT = RUN / "runtime/Игра QA"
MC = ROOT / "Minecraft"
PERSONAL = MC / "Personal"
SESSIONS = PERSONAL / "ClientSessions"
EXE = ROOT / "LANMinecraft.exe"
JAVA = MC / "Launcher/JavaRuntimes/runtime/windows-x64/temurin-25.0.4.1+1/bin/javaw.exe"
PACK = "Minecraft Java Edition"
REPO = "Minecraft-Java-Edition"
INSTANCE = PERSONAL / "Instances" / PACK
WORLD = MC / "Worlds" / PACK / "QuickPlay-QA"
LATEST = INSTANCE / "logs/latest.log"
MAIN = "LANMinecraft.Rust.MainWindow"
# This fixture pins client 26.3. SDL creates two hidden helpers alongside
# the one visible game window. Bind only the latter to the Java process.
GAME = "SDL_app"
OBSERVER = "LANMinecraft.Playtime"
GIB = 1 << 30


def plain(path):
    require(path.is_absolute() and path.is_relative_to(PROJECT), "outside project")
    for item in (path, *path.parents):
        require(not item.lstat().st_file_attributes & stat.FILE_ATTRIBUTE_REPARSE_POINT,
                "linked path")
    require(path.resolve(strict=True) == path, "redirected path")
    return path


def read(path, limit=1 << 20):
    with plain(path).open("rb") as stream:
        data = stream.read(limit + 1)
    require(len(data) <= limit, "oversized input")
    return data


def digest(path):
    with plain(path).open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def unique(pairs):
    require(len({key.casefold() for key, _ in pairs}) == len(pairs), "duplicate fields")
    return dict(pairs)


def document(path):
    return json.loads(read(path).decode("utf-8-sig"), object_pairs_hook=unique)


def profile(settings):
    require(settings.get("playerName") == "ExamplePlayer"
            and settings.get("clientRelativePath") == PACK
            and settings.get("maxMemoryGb") == 4
            and settings.get("addedPackRelativePaths") == [PACK]
            and not settings.get("skinPath"), "unexpected QA profile")


def identity(sha):
    require(document(RUN / "RUN.json")["owner"] == "Codex LANMinecraft Rust"
            and read(ROOT / ".runtime-qa") == b"lm-runtime-qa"
            and read(ROOT / ".desktop-qa") == b"lm-desktop-qa", "wrong fixture")
    require(re.fullmatch("[0-9a-f]{64}", sha) and digest(EXE) == sha, "launcher pin")
    profile(document(PERSONAL / "settings.json"))
    plain(JAVA)


def recorded():
    path = PERSONAL / "time.json"
    if not os.path.lexists(path):
        return 0
    data = document(path)
    value = data.get(REPO, 0)
    require(set(data) <= {REPO} and type(value) is int and value >= 0, "counter schema")
    return value


def preflight(sha):
    identity(sha)
    require(not recorded(), "nonzero initial time")
    for parent in (MC / "Packs", PERSONAL / "Instances"):
        require(not os.path.lexists(plain(parent) / PACK), "existing installation")
    require(not any(plain(WORLD.parent).iterdir()), "world directory in use")
    require(not any(plain(SESSIONS).glob("*.json")), "existing session")
    usage = subprocess.run([sys.executable, "-B", "tools/workspace_storage.py", "--check"],
                           cwd=PROJECT, capture_output=True, check=True, timeout=90)
    check = json.loads(usage.stdout)
    require(check["complete"] and check["within_budget"]
            and check["budget_bytes"] - check["unique_bytes"] >= 3 * GIB
            and shutil.disk_usage(ROOT).free >= 4 * GIB, "storage headroom")
    require(win32api.GlobalMemoryStatusEx()["AvailPhys"] >= 6 * GIB, "RAM headroom")
    require(shutil.which("pwsh.exe"), "PowerShell 7 required")
    plain(HERE / "PlayButton.ps1")
    return digest(JAVA)


def wait(seconds, check, reason):
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        result = check()
        if result:
            return result
        time.sleep(0.35)
    raise QAError(reason)


def sdk_marks():
    log = PERSONAL / "Logs/logs.log"
    try:
        with plain(log).open("rb") as source:
            inode = os.fstat(source.fileno()).st_ino
            return inode, source.read(8 << 20).count(b"Desktop QA Steam SDK ready")
    except FileNotFoundError:
        return None, 0


def session():
    paths = list(plain(SESSIONS).glob("*.json"))
    require(len(paths) <= 1, "multiple sessions")
    if paths:
        data = document(paths[0])
        require(paths[0].stem == str(data["ProcessId"]) and data["PackRelativePath"] == PACK,
                "wrong session")
        if data.get("PlaytimeRepository") == REPO:
            return data


def joined():
    if not os.path.lexists(LATEST):
        return False
    log = read(LATEST, 8 << 20)
    return any(b"ExamplePlayer joined the game" in line
               or b"ExamplePlayer" in line and b"logged in with entity id" in line
               for line in log.splitlines())


def chunks():
    def fail(exc):
        raise exc

    found = False
    for path, dirs, files in plain(WORLD).walk(on_error=fail):
        for name in dirs:
            plain(path / name)
        for name in files:
            if name.endswith(".mca") and plain(path / name).stat().st_size > 8192:
                found = True
    return found


def saved_ticks(data):
    require(b"\x08\x00\x09LevelName\x00\x0cQuickPlay-QA" in data, "wrong world")
    marker = b"\x04\x00\x04Time"
    offset = data.index(marker) + len(marker)
    require(len(data) >= offset + 8, "truncated ticks")
    value = int.from_bytes(data[offset:offset+8], "big", signed=True)
    require(value > 0, "no world progress")
    return value


def verify_save():
    log = read(LATEST, 8 << 20)
    require(joined() and b"Stopping server" in log, "missing joined session or stop")
    closing = log.rsplit(b"Stopping server", 1)[1]
    require(b"Saving players" in closing and b"Saving worlds" in closing
            and all(f"Saving chunks for level 'ServerLevel[QuickPlay-QA]'/minecraft:{dim}".encode()
                    in closing for dim in ("overworld", "the_end", "the_nether")), "incomplete save")
    require(not any(s in log for s in (b"Falling back to the default settings with a random world seed",
                b"Exception stopping the server", b"Failed to save chunk", b"Failed to save player",
                b"Exception in server tick loop", b"Encountered an unexpected exception")), "game errors")
    level = plain(WORLD / "level.dat")
    require(0 < level.stat().st_size <= 16 << 20 and chunks(), "missing world files")
    with gzip.open(level) as source:
        raw = source.read((32 << 20) + 1)
    require(len(raw) <= 32 << 20, "oversized NBT")
    return {"levelSha256": digest(level), "ticks": saved_ticks(raw), "savedDimensions": 3}


def open_launcher(group, sha):
    identity(sha)
    prior_log, before = sdk_marks()

    def ready():
        # Maintenance may rotate logs.log at startup, including on reopen.
        app.check()
        log, count = sdk_marks()
        return count > (before if log == prior_log else 0)

    app = group.spawn(EXE, ROOT)
    hwnd = wait(100, lambda: app.window(MAIN), "no launcher window")
    wait(90, ready, "SDK not confirmed")
    app.check()
    return app, hwnd


def button(app, hwnd, sha, mode):
    require(hwnd == app.window(MAIN), "launcher window changed")
    identity(sha)
    helper = app.group.spawn(
        Path(shutil.which("pwsh.exe")), ROOT, "-NoProfile", "-NonInteractive", "-NoLogo",
        "-File", HERE / "PlayButton.ps1", "-SubjectId", app.pid, "-Birth", app.birth,
        "-Window", hwnd, "-Desktop", app.group.name, "-Sha256", sha, "-Mode", mode)
    helper.exit(100)
    app.check()


def watch(group, app, pin, invoked):
    def started_game():
        app.check()
        return session()

    data = wait(540, started_game, "no tracked game")
    game = group.attach(data["ProcessId"], JAVA)
    started = datetime.fromisoformat(data["StartedUtc"]).astimezone(timezone.utc).timestamp()
    require(abs(started - (game.birth - 116444736000000000) / 1e7) < 0.001
            and psutil.Process(game.pid).ppid() == app.pid and digest(JAVA) == pin, "game identity")
    require((INSTANCE / "saves").is_junction()
            and (INSTANCE / "saves").resolve(strict=True) == plain(WORLD.parent), "wrong saves")
    plain(WORLD / "level.dat")
    plain(WORLD / "data/minecraft/world_gen_settings.dat")
    def world_window():
        game.check()
        return game.window(GAME) if joined() else None

    hwnd = wait(240, world_window, "no joined SDL client")
    others = group.pids() - {app.pid, game.pid}
    require(len(others) == 1, "expected one playtime observer")
    observer = group.attach(others.pop(), EXE)
    require(observer.window(OBSERVER, visible=False), "missing observer window")
    args = psutil.Process(observer.pid).cmdline()
    require(len(args) == 6 and args[1:4] == ["--track-playtime", str(game.pid), str(game.birth)]
            and args[5] == REPO, "wrong observer")
    start = int(args[4])
    require(invoked <= start <= clock(), "wrong observer clock")
    return game, hwnd, observer, start, data


def checkpoint(game, observer, start, previous):
    def charged():
        game.check()
        observer.check()
        current = recorded()
        require(previous <= current <= (clock() - start) // 10000, "non-monotonic or duplicate time")
        return current if current > previous else None

    return wait(46, charged, "missing 30-second checkpoint")


def exercise(group, sha, pin):
    print("stage=launch", flush=True)
    app, hwnd = open_launcher(group, sha)
    invoked = clock()
    button(app, hwnd, sha, "Play")
    print("stage=join", flush=True)
    game, client, observer, start, session_data = watch(group, app, pin, invoked)
    button(app, hwnd, sha, "Running")
    app.close_window(hwnd, MAIN)
    app.exit(45)
    print("stage=detached", flush=True)
    prior = recorded()
    detached = checkpoint(game, observer, start, prior)
    require(group.pids() == {game.pid, observer.pid}, "unexpected detached process")
    print("stage=resume", flush=True)
    second, window = open_launcher(group, sha)
    button(second, window, sha, "Running")
    require(session() == session_data and game.window(GAME) == client, "different game")
    require(not document(PERSONAL / "settings.json").get("selectedWorldRelativePath"),
            "automatic selection saved while the JVM is running")
    resumed = checkpoint(game, observer, start, recorded())
    require(group.pids() == {second.pid, game.pid, observer.pid}, "duplicate observer")
    # Bound the final checkpoint with exactly the observer's own clock.
    time.sleep(3)
    lower = (clock() - start) // 10000
    game.close_window(client, GAME)
    game.exit(100)
    observer.exit(12)
    upper = (clock() - start) // 10000
    total = recorded()
    require(prior < detached < resumed < total and lower <= total <= upper, "incorrect elapsed time")
    print("stage=saved", flush=True)
    result = verify_save()
    button(second, window, sha, "Idle")
    second.close_window(window, MAIN)
    second.exit(45)
    # Windows can signal the last process handle a moment before its Job
    # membership disappears. Keep the bound short, never accept a live child.
    wait(5, lambda: not group.pids(), "unfinished shutdown")
    require(recorded() == total, "counter changed after shutdown")
    settings = document(PERSONAL / "settings.json")
    profile(settings)
    require(settings.get("selectedWorldRelativePath") == str(WORLD.relative_to(MC / "Worlds")),
            "missing automatic selection after exit")
    require(not any(plain(SESSIONS).glob("*.json")), "finished session was not retired")
    return dict(result, launcherSha256=sha, javaSha256=pin, playInvocations=1,
                resumedSameSession=True, idleAfterExit=True, worldSelectedAfterExit=True,
                sessionRetired=True, detachedMs=detached,
                beforeDetachedMs=prior, resumedMs=resumed, totalMs=total,
                elapsedBoundsMs=[lower, upper])


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--sha256", required=True, type=str.lower)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--run", action="store_true", help="Invoke Play once and verify the persisted game")
    mode.add_argument("--window-only", action="store_true", help="Check resizing and PrintWindow, no Play")
    args = parser.parse_args()
    pin = preflight(args.sha256)
    print("preflight=ok", flush=True)
    if args.window_only:
        import frame
        result = Group().exercise(lambda group: frame.exercise(group, args.sha256, sys.modules[__name__]))
        print(json.dumps(result, separators=(",", ":")))
        if not result["printWindow"]["captured"]:
            sys.exit(2)
    elif args.run:
        result = Group().exercise(lambda group: exercise(group, args.sha256, pin))
        print(json.dumps(result, separators=(",", ":")))


if __name__ == "__main__":
    try:
        main()
    except Exception as exc:
        # Only fixed failure categories reach stdout. No paths, full logs or identities.
        print("FAILED", str(exc) if type(exc) is QAError else type(exc).__name__)
        sys.exit(1)
