"""Compare a private Clayblock launch against the two Rust QuickPlay logs.

Needs Python 3.12, psutil, pywin32 and PowerShell 7 (.NET 10). By default
only the 558 command builder runs. --run gates a single real Java process.
"""
import argparse
from contextlib import contextmanager
import gzip
import hashlib
import json
import os
from pathlib import Path
import re
import secrets
import shutil
import stat
import struct
import subprocess
import sys
import time

import psutil
import win32api
import win32con
import win32gui
import win32job
import win32process


TOOLS = Path(__file__).resolve().parent
PROJECT = TOOLS.parents[2]
RUN = PROJECT / "artifacts/agent-runs/rust-migration"
SOURCE = RUN / "runtime/Игра QA/Minecraft"
WORK = RUN / "compare-clayblock"
MC = WORK / "Minecraft"
GAME = MC / "Personal/Instances/Clayblock"
HOME = MC / "Personal/Home"
TEMP = MC / "Personal/Temp"
WORLD = GAME / "saves/QuickPlay-QA"
JAVA = "temurin-21.0.12.1+1"
REFERENCE = RUN / "reference/Minecraft/Launcher/Bootstrap/app" / (
    "599fd1812c07a10318ebceb2e4acb12a2ef712f8bdc6a34c51dedf76f0b4bb1a")
DLLS = {
    "LANMinecraft": "12c95a99774a32b86b987eb42ddb6ca5a425f3d472e1857c46be10288c8d8c15",
    "CmlLib.Core": "d5adea8e78d791f2c6c2f18b0b6b9fd3f780497ae9ae51f47c4c0dd92bc0b14d",
    "CmlLib.Core.Commons": "e4002b97ad37a823b2274ca384472a5d52e1e42b34abde2e1f1ca9280b59e97b",
    "ICSharpCode.SharpZipLib": "fbd3eea41bb63c2f0300836ece2ce2c66cdbc7999655f62d5ff7149d3493fda9",
}
PACK = "b02b7309352db539f00bc284cb3abf565ae03e07421d23ad68a73754b522c232"
RUNTIME = "c2283e930a8847b5969426bbaab72abc6157c5242ef64c8246d4812c6aa6736b"
JDK = "0ca7d0c1751736ed47c1a07e2328bfb7aed02aac47e2ba312aabe32428973ef5"
CATALOG = "90e644689c0541d384967b93a54ed83b93c9a94ab6c4fecfb7a2ff09d285b10f"
REVISION = "5b4424749afe2684dea52fc138ba262933fa80aa"
SOUL = "37d2bb5ccce5f77dc5a640b2c3cf264775b1e2829834786edcf803b6e9136822"
GIB = 1 << 30


def require(condition, message):
    if not condition:
        raise RuntimeError(message)


def digest(data):
    return hashlib.sha256(data).hexdigest()


def file_sha(path):
    with path.open("rb") as f:
        return hashlib.file_digest(f, "sha256").hexdigest()


def ordinary(path):
    mode = path.lstat()
    require(not mode.st_file_attributes & stat.FILE_ATTRIBUTE_REPARSE_POINT,
            f"Unexpected redirected file or directory: {path.name}")
    return mode


def checked(path):
    require(path.is_absolute() and path.is_relative_to(PROJECT) and ".." not in path.parts,
            "Unexpected QA location")
    for part in reversed([path, *path.parents]):
        ordinary(part)
    return path


def document(path):
    return json.loads(checked(path).read_text("utf-8-sig"))


def identity():
    require(os.name == "nt", "Windows only")
    require(document(RUN / "RUN.json")["owner"] == "Codex LANMinecraft Rust", "Unexpected owner")
    require(checked(SOURCE.parent / ".runtime-qa").read_bytes() == b"lm-runtime-qa",
            "Expected the staged QA installation")
    checked(SOURCE)
    audit = subprocess.run([sys.executable, "-B", "tools/workspace_storage.py", "--check"],
                           cwd=PROJECT, stdout=subprocess.PIPE, check=True)
    report = json.loads(audit.stdout)
    require(report["complete"] and report["unique_bytes"] + 2 * GIB < report["budget_bytes"]
            and shutil.disk_usage(RUN).free > 3 * GIB, "Insufficient workspace headroom")


def fail_walk(error):
    raise error


def inventory(root):
    checked(root)
    for base, folders, files in root.walk(on_error=fail_walk):
        for name in folders + files:
            require(name.casefold() != ".git", "Unexpected repository in QA tree")
            ordinary(base / name)
        for name in files:
            yield base / name


@contextmanager
def stage():
    identity()
    nonce = secrets.token_hex(16)
    WORK.mkdir()  # Fixed direct child. A leftover/active run must never be reused.
    owner = WORK / ".owner"
    owner.write_text(nonce, encoding="ascii")
    try:
        yield nonce
    finally:
        require(checked(WORK).resolve() == RUN.resolve() / "compare-clayblock" and
                checked(owner).read_text("ascii") == nonce, "Refusing cleanup of unrelated data")
        for _ in inventory(WORK):
            pass
        shutil.rmtree(WORK)


def verify_list(rows, expected):
    # Receipts' local mtimes vary by installation. Bind names, lengths and
    # SHA-256 of every byte before using any of the paths from a receipt.
    for key, length, sha in rows:
        require(isinstance(length, int) and 0 <= length < GIB and re.fullmatch("[a-f0-9]{64}", sha)
                and all(s and s not in (".", "..") and s.rstrip(" .") == s for s in key.split("/"))
                and not any(c in key for c in "\\:\t\r\n"), "Invalid receipt entry")
    data = "".join(f"{key}\t{length}\t{sha}\n" for key, length, sha in sorted(rows))
    require(digest(data.encode()) == expected, "Different reference bytes or file inventory")


def copy_verified(source, dest, sha, size=None):
    require(source.is_relative_to(SOURCE) or source.is_relative_to(REFERENCE), "Unexpected source")
    require(dest.is_relative_to(WORK) and ".." not in dest.parts, "Unexpected destination")
    checked(source)
    if size is not None:
        require(source.stat().st_size == size, "Source size mismatch")
    dest.parent.mkdir(parents=True, exist_ok=True)
    checked(dest.parent)
    with source.open("rb") as src, dest.open("xb") as out:
        shutil.copyfileobj(src, out, 1024 * 1024)
    require(ordinary(dest).st_nlink == 1 and file_sha(dest) == sha, f"Copy differs: {dest.name}")


def seed():
    # Byte-level equivalent of runtime/src/qa_world.rs for Minecraft 1.21.1.
    def string(text):
        return struct.pack(">H", len(text)) + text.encode("ascii")

    def tag(kind, name, value):
        return bytes([kind]) + string(name) + value

    def text(key, value):
        return tag(8, key, string(value))

    def number(key, value):
        return tag(3, key, struct.pack(">i", value))

    def compound(name, *children):
        return tag(10, name, b"".join(children) + b"\x00")

    dims = []
    for name, preset in (("overworld", "overworld"), ("the_nether", "nether"), ("the_end", "end")):
        dim, settings = "minecraft:" + name, "minecraft:" + preset
        biome = (text("type", dim) if name == "the_end" else
                 text("type", "minecraft:multi_noise") + text("preset", settings))
        dims.append(compound(dim, text("type", dim), compound("generator",
                    text("type", "minecraft:noise"), text("settings", settings),
                    compound("biome_source", biome))))
    data = compound("", compound("Data", text("LevelName", WORLD.name),
        number("DataVersion", 3955), number("version", 19133), number("GameType", 1),
        tag(4, "Time", bytes(8)), compound("Version", text("Name", "1.21.1"),
        text("Series", "main"), number("Id", 3955), tag(1, "Snapshot", b"\x00")),
        compound("DataPacks", tag(9, "Enabled", b"\x08\x00\x00\x00\x01" + string("vanilla")),
                 tag(9, "Disabled", b"\x08\x00\x00\x00\x00")),
        compound("WorldGenSettings", tag(4, "seed", struct.pack(">q", 558)),
                 tag(1, "generate_structures", b"\x01"), tag(1, "bonus_chest", b"\x00"),
                 compound("dimensions", *dims))))
    WORLD.mkdir(parents=True)
    (WORLD / "level.dat").write_bytes(gzip.compress(data, compresslevel=1, mtime=0))
    return digest(data)


def prepare():
    for name, sha in DLLS.items():
        copy_verified(REFERENCE / (name + ".dll"), WORK / "ref" / (name + ".dll"), sha)
    launcher = SOURCE / "Launcher"
    catalog = document(launcher / "Components/catalog.json")["catalogJson"].encode()
    require(digest(catalog) == CATALOG, "Unreviewed component snapshot")
    (WORK / "catalog.json").write_bytes(catalog)
    pack = SOURCE / "Packs/Clayblock"
    for source, receipt, pin in [
        (pack, pack / ".portable-pack-sync.json", PACK),
        (launcher, launcher / "PackRuntimes/Clayblock/.portable-runtime.json", RUNTIME),
    ]:
        doc = document(receipt)
        if pin == PACK:
            require(doc["revision"] == REVISION, "Unexpected pack revision")
        rows = [(k, v["sizeBytes"], v["sha256"]) for k, v in doc["files"].items()]
        verify_list(rows, pin)
        for key, size, sha in rows:
            if pin == RUNTIME:
                dest = MC / "Launcher" / key
            elif key.startswith("launcher/") or key == "portable-pack.json":
                dest = MC / "Packs/Clayblock" / key
            else:
                dest = GAME / key
            copy_verified(source / key, dest, sha, size)
    jdk = launcher / "JavaRuntimes/runtime/windows-x64" / JAVA
    # Local receipts and diagnostic output are not part of the pinned JDK.
    rows = [(p.relative_to(jdk).as_posix(), p.stat().st_size, file_sha(p))
            for p in inventory(jdk) if p not in (jdk / ".portable-java.json", jdk / "bin/debug.log")]
    verify_list(rows, JDK)
    for key, size, sha in rows:
        copy_verified(jdk / key, WORK / "jdk" / key, sha, size)
    for path in (HOME / "AppData/Roaming", HOME / "AppData/Local", TEMP):
        path.mkdir(parents=True)
    mods = list((GAME / "mods").glob("*.jar"))
    require(len(mods) == 100 and not any(p.name.lower().startswith(("e4steam", "e4mc")) for p in mods)
            and file_sha(GAME / "mods/soulgravestone-1.0.2.jar") == SOUL, "Unexpected mods")
    (GAME / "options.txt").write_bytes(b"guiScale:1\nmusic:0.0\nsound:0.0\nsoundCategory_master:0.0\n")
    seed_sha = seed()
    size = sum(path.stat().st_size for path in inventory(WORK))
    require(size < 3 * GIB // 2, "Private copy is too big")
    return {"bytes": size, "seedSha256": seed_sha, "packRevision": REVISION, "mods": len(mods),
            "soulSha256": SOUL, "publicDllSha256": DLLS["LANMinecraft"]}

def shell_environment():
    env = {k: os.environ[k] for k in ("SystemRoot", "WINDIR", "ComSpec", "NUMBER_OF_PROCESSORS",
                                      "PROCESSOR_ARCHITECTURE")}
    env.update(TEMP=str(TEMP), TMP=str(TEMP), HOME=str(HOME), USERPROFILE=str(HOME),
               LOCALAPPDATA=str(HOME / "AppData/Local"), APPDATA=str(HOME / "AppData/Roaming"),
               PSModuleAnalysisCachePath=str(TEMP / "module-cache"),
               POWERSHELL_TELEMETRY_OPTOUT="1", POWERSHELL_UPDATECHECK="Off",
               DOTNET_CLI_HOME=str(HOME), DOTNET_CLI_TELEMETRY_OPTOUT="1",
               PATH=f"{WORK / 'jdk/bin'};{Path(env['SystemRoot']) / 'System32'}")
    return env


def verify_command(plan):
    argv = plan["argv"]
    require(Path(plan["exe"]) == WORK / "jdk/bin/javaw.exe" and
            Path(plan["cwd"]) == GAME and argv[-2:] == ["--quickPlaySingleplayer", WORLD.name],
            "Wrong target")
    require(argv.count("--quickPlaySingleplayer") == 1 and argv.count("--gameDir") == 1
            and Path(argv[argv.index("--gameDir") + 1]) == GAME, "Wrong world or instance")
    require("-javaagent:config/lanminecraft/experimental-world-confirmation.jar" in argv
            and "-Dlog4j.configurationFile=config/log4j2.xml" in argv, "Missing pack JVM policy")
    for key, value in plan["environment"].items():
        require(shell_environment().get(key.upper()) == value or
                shell_environment().get(key) == value, "Non-private Java environment")
    lowered = {k.lower(): v for k, v in plan["environment"].items()}
    for key in ("temp", "tmp", "home", "userprofile", "appdata", "localappdata"):
        require(Path(lowered[key]).is_relative_to(WORK), "Unexpected profile")
    for arg in argv:
        require(not arg.startswith("@") and not re.search(r"[\x00\r\n]|\\{2}|//|(?:^|[\\/])\.\.[\\/]", arg),
                "Unexpected nested argument or network path")
        for match in re.finditer(r"[a-zA-Z]:[\\/]", arg):
            require(arg[match.start():].replace("/", "\\").lower().startswith(str(WORK).lower() + "\\"),
                    "Non-private CmlLib argument")
    for option in ("-p", "-cp"):
        require(option in argv, f"Missing classpath: {option}")
        for item in argv[argv.index(option) + 1].split(";"):
            # Both CmlLib 4.0.6 and lm-runtime include the absent loader
            # placeholder. NeoForge explicitly ignores it in -DignoreList.
            placeholder = MC / "Launcher/Shared/versions/neoforge-21.1.219/neoforge-21.1.219.jar"
            if option == "-cp" and Path(item) == placeholder and not os.path.lexists(placeholder):
                require("-DignoreList=client-extra,neoforge-21.1.219.jar" in argv, "Unexpected loader")
                continue
            require(Path(item).is_relative_to(WORK) and checked(Path(item)).is_file(),
                    "Unstaged classpath member")
    if plan["usedArgFile"]:
        path = Path(plan["final"][0][1:])
        boundary = argv.index("cpw.mods.bootstraplauncher.BootstrapLauncher") + 1
        require(plan["final"][0].startswith("@") and path.parent == MC / "Launcher/LaunchArguments"
                and checked(path).is_file() and path.stat().st_size <= (1 << 20)
                and plan["final"][1:] == argv[boundary:],
                "Unexpected Java argument file")
        require([json.loads(line) for line in path.read_text("mbcs").splitlines()] == argv[:boundary],
                "The argument file does not contain the verified classpath")
    else:
        require(plan["final"] == argv, "Final argument mismatch")
    return {"argc": len(argv), "argFile": plan["usedArgFile"], "pathsVerified": True}


def wait_for(child, path, timeout):
    end = time.monotonic() + timeout
    while time.monotonic() < end:
        if path.is_file() and path.stat().st_size:
            return
        if child.poll() is not None:
            break
        time.sleep(.1)
    raise RuntimeError(f"PowerShell did not produce {path.name}")


def enough_memory():
    require(psutil.virtual_memory().available >= 10 * GIB, "Less than 10 GiB available")
    require(not any((p.info["name"] or "").casefold() in ("javaw.exe", "java.exe")
                    for p in psutil.process_iter(["name"])), "Another Java process is running")


def close_game(child):
    wait_for(child, WORK / "child.pid", 20)
    pid = int(checked(WORK / "child.pid").read_text("ascii"))
    game = psutil.Process(pid)
    require(game.ppid() == child.pid and Path(game.exe()) == WORK / "jdk/bin/javaw.exe",
            "Unexpected Java child")
    latest = GAME / "logs/latest.log"
    deadline = time.monotonic() + 280
    ready = None
    requested = False
    check_size_at = time.monotonic() + 5
    while child.poll() is None:
        require(time.monotonic() < deadline, "World startup or shutdown timed out")
        if time.monotonic() >= check_size_at:
            require(sum(p.stat().st_size for p in inventory(WORK)) < 2 * GIB, "Private fixture exceeded 2 GiB")
            check_size_at = time.monotonic() + 5
        if latest.is_file():
            require(checked(latest).stat().st_size < 16 << 20, "Oversized game log")
            if ready is None:
                log = latest.read_text("utf8", errors="replace")
                if re.search("ExamplePlayer.*(joined the game|logged in with entity id)", log):
                    ready = time.monotonic()
            if not requested and ready and time.monotonic() - ready >= 10:
                def owned(hwnd, found):
                    if (win32process.GetWindowThreadProcessId(hwnd)[1] == pid
                            and win32gui.IsWindowVisible(hwnd) and win32gui.GetClassName(hwnd) == "GLFW30"):
                        found.append(hwnd)
                    return True
                windows = []
                win32gui.EnumWindows(owned, windows)
                require(len(windows) == 1 and game.is_running()
                        and win32process.GetWindowThreadProcessId(windows[0])[1] == pid,
                        "Missing unique game window")
                win32gui.PostMessage(windows[0], win32con.WM_CLOSE, 0, 0)
                requested = True
        time.sleep(.35)
    require(requested and child.returncode == 0, "The test game did not close normally")
    result = diagnose(checked(latest).read_bytes())
    require(result["allDimensionsSaved"] and result["allChunksSaved"]
            and any((WORLD / "region").glob("*.mca")), "The game did not save")
    return dict(result, exitCode=child.returncode, levelSha256=file_sha(WORLD / "level.dat"))


def diagnose(raw):
    log = raw.decode("utf-8", errors="replace")
    _, stop, closing = log.rpartition("Stopping server")
    _, saved, after = closing.partition("All chunks are saved")
    worlds = all("Saving chunks for level 'ServerLevel[QuickPlay-QA]'/minecraft:" + dim in closing
                 for dim in ("overworld", "the_end", "the_nether"))
    require("--quickPlaySingleplayer" in log and "Soul Gravestone 1.0.2" in log
            and "ExamplePlayer" in log and "neoforge-21.1.219" in log, "Different client profile")
    return {"logSha256": digest(raw), "allDimensionsSaved": bool(stop and worlds),
            "allChunksSaved": bool(saved), "soulUnloadAfterSave": all(x in after for x in (
                "Cannot get config value before config is loaded.",
                "soulgravestone@1.0.2/com.nouho.soulgravestone.Config.onLoad(Config.java:114)",
                "ModConfigEvent$Unloading", "Uncaught exception in server thread"))}


def rust_logs():
    base = SOURCE / "Personal/Instances/Clayblock/logs"
    latest = checked(base / "latest.log")
    previous = sorted(base.glob("????-??-??-*.log.gz"), key=lambda f: f.stat().st_mtime_ns)
    require(previous and latest.stat().st_size < 16 << 20, "Missing staged Rust QuickPlay logs")
    with gzip.open(checked(previous[-1]), "rb") as stream:
        first = stream.read(16 << 20)
    return [diagnose(first), diagnose(latest.read_bytes())]


def run(nonce, allow_game):
    job = win32job.CreateJobObject(None, "Local\\LANMinecraft-QA-" + secrets.token_hex(16))
    kind = win32job.JobObjectExtendedLimitInformation
    limits = win32job.QueryInformationJobObject(job, kind)
    limits["BasicLimitInformation"]["LimitFlags"] |= win32job.JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
    win32job.SetInformationJobObject(job, kind, limits)
    command = [shutil.which("pwsh.exe"), "-NoProfile", "-NoLogo", "-NonInteractive", "-File",
               str(checked(TOOLS / "Prepare.ps1"))]
    child = None
    try:
        child = subprocess.Popen(command, cwd=WORK, env=shell_environment(), stdin=subprocess.PIPE,
                                 creationflags=win32process.CREATE_NO_WINDOW)
        handle = win32api.OpenProcess(win32con.PROCESS_SET_QUOTA | win32con.PROCESS_TERMINATE,
                                      False, child.pid)
        try:
            win32job.AssignProcessToJobObject(job, handle)
        finally:
            handle.Close()
        child.stdin.write(f"{nonce}\n".encode())
        child.stdin.flush()
        wait_for(child, WORK / "verify.json", 75)
        report = verify_command(document(WORK / "verify.json"))
        if allow_game:
            enough_memory()
            child.stdin.write(f"launch-{nonce}\n".encode())
            child.stdin.close()
            report["reference"] = close_game(child)
        else:
            child.stdin.close()
            require(child.wait(timeout=15) == 0 and not (WORK / "child.pid").exists(),
                    "Preflight did not terminate cleanly")
        return report
    finally:
        job.Close()
        if child is not None:
            if child.poll() is None:
                child.kill()
                child.wait(timeout=10)
            child.stdin.close()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--run", action="store_true", help="Start a single isolated Java client under 558")
    args = parser.parse_args()
    with stage() as nonce:
        report = {"rustLogs": rust_logs()}
        report.update(prepare())
        report.update(run(nonce, args.run))
    print(json.dumps(report, ensure_ascii=False, indent=2))


if __name__ == "__main__":
    main()
