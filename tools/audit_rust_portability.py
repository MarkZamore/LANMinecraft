"""Windows QA under an ordinary token. No network, registry writes, raw traces or drivers in observer.
Directory changes have no originating PID. Never infer a writer from correlation alone.
"""
from __future__ import annotations

import argparse
from collections import Counter
import ctypes as c
from ctypes import wintypes as w
import hashlib
import json
import os
from pathlib import Path
import struct
import subprocess
import sys
import threading
import time
import winreg

PROJECT = Path(__file__).resolve().parents[1]
BASE = PROJECT / "artifacts" / "agent-runs"
SHA558 = "169a48dc12274c3fcb29dd6d9d9e89c6feb6d7ccba11826979e9d9913e95b1c4"
K = c.WinDLL("kernel32", use_last_error=True)
U = c.WinDLL("user32", use_last_error=True)
H = w.HANDLE
D = w.DWORD
P = c.c_void_p
HWND_CALLBACK = c.WINFUNCTYPE(w.BOOL, H, P)


def bind(lib, name, result, *args):
    fn = getattr(lib, name)
    fn.argtypes = list(args)
    fn.restype = result
    return fn


create = bind(K, "CreateFileW", H, w.LPCWSTR, D, D, P, D, D, H)
read_changes = bind(K, "ReadDirectoryChangesW", w.BOOL, H, P, D, w.BOOL, D, P, P, P)
close = bind(K, "CloseHandle", w.BOOL, H)
cancel_io = bind(K, "CancelIoEx", w.BOOL, H, P)
get_io = bind(K, "GetProcessIoCounters", w.BOOL, H, P)
enum_modules = bind(K, "K32EnumProcessModules", w.BOOL, H, P, D, P)
module_name = bind(K, "K32GetModuleBaseNameW", D, H, H, w.LPWSTR, D)
enum_windows = bind(U, "EnumWindows", w.BOOL, HWND_CALLBACK, P)
window_process = bind(U, "GetWindowThreadProcessId", D, H, P)
window_class = bind(U, "GetClassNameW", D, H, w.LPWSTR, c.c_int)
window_text = bind(U, "GetWindowTextW", c.c_int, H, w.LPWSTR, c.c_int)
post = bind(U, "PostMessageW", w.BOOL, H, w.UINT, w.WPARAM, w.LPARAM)
open_mutex = bind(K, "OpenMutexW", H, D, w.BOOL, w.LPCWSTR)


def ordinary(path: Path) -> bool:
    return not (path.lstat().st_file_attributes & 0x400)


def digest(path):
    with path.open("rb") as f:
        return hashlib.file_digest(f, "sha256").hexdigest()


def classify(root, relative):
    # Keep unrelated applications' and private files' names out of the report.
    path = relative.lower().replace("\\", "/")
    if root == "installation":
        parts = path.split("/")
        if parts[0] != "minecraft":
            return "EXE" if path == "lanminecraft.exe" else "outside-Minecraft"
        return "Minecraft/" + (parts[1] if len(parts) > 1 and parts[1] in
                               {"personal", "launcher", "worlds", "packs"} else "other")
    if root == "documents" and (path == PROJECT.name.lower() or path.startswith(PROJECT.name.lower() + "/")):
        return None
    if root == "local" and path.startswith("temp/"):
        root, path = "temp", path[5:]
    if "lanminecraft" in path:
        return root + "/launcher-name"
    for needle, category in (
        ("gameoverlay_renderer", "overlay"), ("powershell/", "PowerShell"),
        (".net/", "dotnet"), ("dotnet", "dotnet"), ("clr", "clr"), ("wpf", "WPF"),
        ("nvidia/", "GPU"), ("d3dscache/", "GPU"), ("amd/", "GPU"),
        ("microsoft/windows/", "Windows"), (".minecraft/", "Minecraft"),
        ("fontcache", "fontcache"), ("steam/", "Steam"),
    ):
        if needle in path:
            return root + "/" + category
    return root + "/other"


class Watch(threading.Thread):
    """One bounded synchronous reader per directory, equivalent to FileSystemWatcher."""
    def __init__(self, label, root, product_only=False):
        super().__init__(daemon=True)
        self.label = label
        self.root = root
        self.product_only = product_only
        self.counts = Counter()
        self.stopped = threading.Event()
        self.handle = create(str(root), 1, 7, None, 3, 0x02000000, None)
        if self.handle == P(-1).value:
            raise c.WinError(c.get_last_error())
        self.issue = None
        self.ready = threading.Event()

    def run(self):
        data = c.create_string_buffer(65536)
        size = D()
        events = 0
        self.ready.set()
        while not self.stopped.is_set():
            # Name, directory name, size and last write. No access notifications.
            ok = read_changes(self.handle, data, len(data), True, 1 | 2 | 8 | 16, c.byref(size), None, None)
            if not ok:
                if not self.stopped.is_set():
                    self.issue = f"win32-{c.get_last_error()}"
                return
            if not size.value:
                self.issue = "overflow"
                return
            start = 0
            while True:
                offset, _, length = struct.unpack_from("<III", data, start)
                name = data[start + 12:start + 12 + length].decode("utf-16le", "replace")
                category = (classify(self.label, name) if not self.product_only
                            or name.partition("\\")[0].casefold() == "lanminecraft" else None)
                if category:
                    self.counts[category] += 1
                events += 1
                if events >= 100000:
                    self.issue = "event-cap"
                    return
                if not offset:
                    break
                start += offset

    def stop(self):
        self.stopped.set()
        for _ in range(10):
            cancel_io(self.handle, None)
            self.join(0.1)
            if not self.is_alive():
                close(self.handle)
                return
        self.issue = "reader-shutdown-timeout"


def main_window(pid):
    handles = []

    @HWND_CALLBACK
    def visit(hwnd, _):
        found = D()
        window_process(hwnd, c.byref(found))
        if found.value == pid:
            text = c.create_unicode_buffer(512)
            window_text(hwnd, text, len(text))
            if text.value == "LANMinecraft":
                window_class(hwnd, text, len(text))
                if text.value.startswith(("LANMinecraft.Rust.MainWindow", "HwndWrapper[")):
                    handles.append(hwnd)
        return True

    enum_windows(visit, None)
    return handles[0] if handles else None


def observed_modules(process):
    mods = (H * 2048)()
    required = D()
    if not enum_modules(int(process._handle), mods, c.sizeof(mods), c.byref(required)):
        return ["enumeration-failed"]
    selected = []
    for addr in mods[:required.value // c.sizeof(H)]:
        buf = c.create_unicode_buffer(512)
        if module_name(int(process._handle), addr, buf, len(buf)):
            name = buf.value.lower()
            if name.startswith(("coreclr.", "clr.", "hostfxr.", "wpfgfx", "presentation",
                                "vcruntime", "steam_api", "webview", "d2d1.", "dwrite.", "mscor")):
                selected.append(name)
    return sorted(selected)


def run_subject(exe, duration):
    instance = open_mutex(0x100000, False, "Local\\LANMinecraft.SingleInstance")
    if instance:
        close(instance)
        raise RuntimeError("Another launcher is running")
    if c.get_last_error() != 2:
        raise c.WinError(c.get_last_error())
    si = subprocess.STARTUPINFO()
    si.dwFlags = subprocess.STARTF_USESHOWWINDOW
    si.wShowWindow = subprocess.SW_HIDE
    p = subprocess.Popen([str(exe)], cwd=exe.parent, startupinfo=si)
    try:
        until = time.monotonic() + 25
        while not (hwnd := main_window(p.pid)):
            if p.poll() is not None or time.monotonic() > until:
                raise RuntimeError("Main window missing")
            time.sleep(.1)
        time.sleep(duration)
        modules = observed_modules(p)
        if p.poll() is not None or hwnd != main_window(p.pid) or not post(hwnd, 0x0010, 0, 0):
            raise RuntimeError("Unable to close verified process window")
        code = p.wait(timeout=30)
        counters = (c.c_uint64 * 6)()
        if not get_io(int(p._handle), counters):
            raise c.WinError(c.get_last_error())
        return dict(exitCode=code, pid=p.pid, modules=modules,
                    ioWriteOps=counters[1], ioWriteBytes=counters[4])
    finally:
        if p.poll() is None:
            p.kill()
            p.wait(timeout=10)

def roots():
    local = Path(os.environ["LOCALAPPDATA"])
    with winreg.OpenKey(winreg.HKEY_CURRENT_USER, r"Software\Microsoft\Windows\CurrentVersion\Explorer\User Shell Folders") as key:
        documents = Path(os.path.expandvars(winreg.QueryValueEx(key, "Personal")[0]))
    paths = dict(local=local, roaming=Path(os.environ["APPDATA"]),
                 low=local.parent / "LocalLow", documents=documents,
                 programdata=Path(os.environ["PROGRAMDATA"]),
                 wintemp=Path(os.environ["SystemRoot"]) / "Temp")
    try:
        with winreg.OpenKey(winreg.HKEY_CURRENT_USER, r"Software\Valve\Steam") as key:
            paths["steamlogs"] = Path(winreg.QueryValueEx(key, "SteamPath")[0]) / "logs"
    except OSError:
        pass
    temp = Path(os.environ["TEMP"])
    if temp.parent != local:
        paths["systemtemp"] = temp
    return paths


def snapshot(installation, external, problems):
    targets = [(key, path / "LANMinecraft", False) for key, path in external.items()
               if key in {"local", "roaming", "low", "programdata"}]
    targets.extend([
        ("installation", installation, True),
        ("PowerShell", external["local"] / "Microsoft/Windows/PowerShell", False),
        ("temp-dotnet", Path(os.environ["TEMP"]) / ".net", False),
        ("temp", Path(os.environ["TEMP"]), False),
    ])
    if "steamlogs" in external:
        targets.append(("steamlogs", external["steamlogs"], False))
    state = {}
    for label, root, recurse in targets:
        pending = [root]
        if not root.is_dir():
            continue
        while pending:
            path = pending.pop()
            try:
                if not ordinary(path):
                    problems.add(f"{label}-reparse")
                    continue
                for item in path.iterdir():
                    try:
                        meta = item.lstat()
                    except FileNotFoundError:
                        # An unrelated temp file may disappear during the walk.
                        problems.add(f"{label}-vanished")
                        continue
                    except OSError:
                        problems.add(f"{label}-incomplete")
                        continue
                    if meta.st_file_attributes & 0x400:
                        problems.add(f"{label}-reparse")
                    elif meta.st_file_attributes & 0x10:
                        if recurse:
                            pending.append(item)
                    else:
                        state[(label, str(item.relative_to(root)))] = (meta.st_size, meta.st_mtime_ns)
                    if len(state) > 100000:
                        raise RuntimeError("Snapshot cap")
            except OSError:
                problems.add(f"{label}-incomplete")
    return state


def observe(phase, installation, duration, control=False):
    paths = roots()
    exe = installation / "LANMinecraft.exe"
    watchers = []
    problems = set()
    sha = digest(exe)
    if installation.name == "reference" and sha != SHA558:
        raise RuntimeError("Not 558")
    updates = installation / "Minecraft/Personal/Updates"
    if updates.exists() and any(p.suffix.lower() in (".exe", ".json") for p in updates.rglob("*")):
        raise RuntimeError("Refusing a pending update")
    before = snapshot(installation, paths, problems)
    activities = Counter()
    start = time.monotonic()
    try:
        for label, folder in {**paths, "installation": installation}.items():
            try:
                if not ordinary(folder):
                    problems.add(f"{label}-reparse")
                    continue
                watch = Watch(label, folder)
                watch.start()
                watchers.append(watch)
                watch.ready.wait(1)
            except OSError as e:
                problems.add(f"{label}-win32-{e.winerror}")
        time.sleep(.15)
        if control:
            details = {}
            time.sleep(duration)
        else:
            details = run_subject(exe, duration)
        time.sleep(1)
    finally:
        for watch in watchers:
            watch.stop()
            if watch.issue:
                problems.add(f"{watch.label}-{watch.issue}")
            activities.update(watch.counts)
    elapsed = round(time.monotonic() - start, 2)
    after = snapshot(installation, paths, problems)
    modified = Counter()
    recognized = set()
    for key in set(before) | set(after):
        if before.get(key) == after.get(key):
            continue
        label, path = key
        category = classify(label, path) if label == "installation" else "external/" + label
        kind = "created" if key not in before else "deleted" if key not in after else "changed"
        modified[f"{category}/{kind}"] += 1
        if label == "installation" and Path(path).name.lower() in {
            "settings.json", "window-placement.json", "logs.log", "bootstrap.log", "time.json",
            "changelog.md", "catalog.json", "pack-hashes.json", ".storage-layout.json",
        }:
            recognized.add(Path(path).name.lower())
    if sha != digest(exe):
        raise RuntimeError("Unexpected EXE change")
    result = dict(phase=phase, elapsed=elapsed, events=activities, delta=modified, files=sorted(recognized),
                  watchers=[w.label for w in watchers], gaps=sorted(problems), **details)
    if not control:
        result["sha256"] = sha
    print(json.dumps(result, sort_keys=True), flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--task", default="rust-migration")
    parser.add_argument("--seconds", type=int, default=8, choices=range(3, 31))
    parser.add_argument("--phase", choices=("control", "reference", "rust", "all"), default="control")
    args = parser.parse_args()
    if not args.task or not all(ch.isalnum() or ch in "_-" for ch in args.task):
        parser.error("Invalid task")
    run = BASE / args.task
    if not (run / "RUN.json").is_file():
        parser.error("Expected a registered QA directory")
    if c.windll.shell32.IsUserAnAdmin():
        parser.error("Use an ordinary non-elevated token")
    subprocess.run([sys.executable, str(PROJECT / "tools/workspace_storage.py"), "--check"],
                   check=True, stdout=subprocess.DEVNULL, cwd=PROJECT)
    for phase, folder in (("control", "reference"), ("reference", "reference"), ("rust", "Лаунчер Rust")):
        if args.phase not in (phase, "all"):
            continue
        install = run / folder
        exe = install / "LANMinecraft.exe"
        if not exe.is_file() or exe.resolve() != exe or not all(ordinary(path) for path in [exe, *exe.parents]):
            parser.error("Expected an isolated QA installation")
        observe(phase, install, args.seconds, phase == "control")


if __name__ == "__main__":
    main()
