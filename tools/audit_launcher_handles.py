"""Sample handles of a single verified, self-launched Windows QA fixture.

Neither handle access rights nor directory notifications prove a particular write.
Never enumerate system handles or collect names of other processes' files.
"""
from __future__ import annotations

import argparse
from collections import Counter
import ctypes as c
from ctypes import wintypes as w
import json
import os
from pathlib import Path
import struct
import subprocess
import sys
import time
import uuid
import winreg

from audit_rust_portability import (
    BASE, PROJECT, D, H, K, P, U, Watch, bind, classify, close, digest, get_io, main_window,
    observed_modules, open_mutex, ordinary, post,
)


class Entry(c.Structure):
    # processsnapshot.h, PSS_HANDLE_ENTRY for x64. TypeSpecificInformation is unused.
    _fields_ = [
        ("handle", H), ("flags", D), ("object_type", D), ("capture_time", w.FILETIME),
        ("attributes", D), ("access", D), ("handle_count", D), ("pointer_count", D),
        ("paged_pool", D), ("nonpaged_pool", D), ("created", w.FILETIME),
        ("type_length", w.WORD), ("type_name", P), ("name_length", w.WORD), ("name", P),
        ("type_specific", c.c_uint64 * 6),
    ]


current = bind(K, "GetCurrentProcess", H)
capture = bind(K, "PssCaptureSnapshot", D, H, D, D, P)
discard = bind(K, "PssFreeSnapshot", D, H, H)
marker_create = bind(K, "PssWalkMarkerCreate", D, P, P)
marker_free = bind(K, "PssWalkMarkerFree", D, H)
walk = bind(K, "PssWalkSnapshot", D, H, D, H, P, D)
foreground = bind(U, "GetForegroundWindow", H)
input_time = bind(U, "GetLastInputInfo", w.BOOL, P)
WRITE = 0x10000 | 0x40000 | 0x80000 | 0x10000000 | 0x40000000
MUTATING = {"File": WRITE | 2 | 4 | 16 | 256, "Key": WRITE | 2 | 4 | 32}


def check(code):
    if code:
        raise c.WinError(code)


def handles(process):
    snapshot, marker, entry = H(), H(), Entry()
    # PSS_CAPTURE_HANDLES | ..._NAME_INFORMATION | ..._BASIC_INFORMATION
    check(capture(process, 4 | 8 | 16, 0, c.byref(snapshot)))
    result, missing = [], 0
    try:
        check(marker_create(None, c.byref(marker)))
        try:
            while True:
                code = walk(snapshot, 2, marker, c.byref(entry), c.sizeof(entry))
                if code == 259:  # ERROR_NO_MORE_ITEMS
                    return result, missing
                check(code)
                if entry.flags & 5 != 5 or not entry.type_name:
                    missing += 1
                    continue
                kind = c.wstring_at(entry.type_name, entry.type_length // 2).rstrip("\0")
                if kind in ("File", "Key"):
                    path = c.wstring_at(entry.name, entry.name_length // 2) if entry.name else ""
                    result.append((kind, entry.access, path.rstrip("\0").casefold(), entry.handle))
        finally:
            check(marker_free(marker))
    finally:
        check(discard(current(), snapshot))


def canary(run):
    probe = run / f"pss-{uuid.uuid4().hex}.tmp"
    f = probe.open("xb+")
    try:
        with f:
            f.write(b"owned probe\n")
            f.flush()
            with winreg.OpenKey(winreg.HKEY_CURRENT_USER, "Software", 0, winreg.KEY_READ) as key:
                own, _ = handles(current())
                import msvcrt
                file_id = msvcrt.get_osfhandle(f.fileno())
                info = next((access, path.endswith(probe.name)) for kind, access, path, h in own
                            if kind == "File" and h == file_id)
                if not info[0] & 2 or not any(
                    kind == "Key" and h == int(key) and path.endswith("\\software")
                    and not access & MUTATING["Key"] for kind, access, path, h in own
                ):
                    raise RuntimeError("Unexpected probe access")
                return {"ownedWriteFile": True, "fileNamed": info[1], "readKeyNamed": True}
    finally:
        probe.unlink()


def imports(exe):
    """Inspect PE32+ import names without mapping or executing the subject."""
    data = exe.read_bytes()

    def unpack(fmt, offset):
        return struct.unpack_from("<" + fmt, data, offset)

    pe, = unpack("I", 60)
    machine, count, size = unpack("HH12xH", pe + 4)
    opt = pe + 24
    if (data[pe:pe + 4] != b"PE\0\0" or machine != 0x8664 or
            unpack("H", opt)[0] != 0x20b or unpack("I", opt + 108)[0] < 14):
        raise ValueError("Expected Windows x64 PE32+")
    sections = [unpack("III", opt + size + 40 * i + 12) for i in range(count)]

    def offset(addr):
        for va, nbytes, start in sections:
            if va <= addr < va + nbytes:
                return start + addr - va
        raise ValueError("Address outside PE sections")

    rva, length = unpack("II", opt + 112 + 8)
    delay, = unpack("I", opt + 112 + 13 * 8)
    start = offset(rva)
    names, ordinals, dlls = set(), 0, 0
    for descriptor in range(start, start + length, 20):
        lookup, name, thunk = unpack("I8xII", descriptor)
        if not name:
            break
        dlls += 1
        pos = offset(lookup or thunk)
        while (entry := unpack("Q", pos)[0]):
            pos += 8
            if entry >> 63:
                ordinals += 1
                continue
            p = offset(entry) + 2
            names.add(data[p:data.index(b"\0", p)].decode("ascii"))
    families = ("Reg", "Nt", "Zw", "SHReg", "CreateProcess", "ShellExecute", "GetTemp",
                "GetProcAddress", "LoadLibrary", "SetEnvironmentVariable", "WritePrivateProfile")
    return dict(dllCount=dlls, ordinalCount=ordinals, delayed=bool(delay), namesCount=len(names),
                selected=sorted(n for n in names if n.startswith(families)
                                and not n.startswith(("Register", "Region"))))


def settings():
    states = {}
    for hive in (winreg.HKEY_CURRENT_USER, winreg.HKEY_LOCAL_MACHINE):
        for view in (winreg.KEY_WOW64_32KEY, winreg.KEY_WOW64_64KEY):
            for key in (r"Software\LANMinecraft", r"Software\MarkZamore\LANMinecraft"):
                try:
                    with winreg.OpenKey(hive, key, 0, winreg.KEY_READ | view) as k:
                        states[hive, view, key] = winreg.QueryInfoKey(k)
                except FileNotFoundError:
                    states[hive, view, key] = None
    return states


def snapshot(install, external):
    """Read metadata of the QA fixture and exact product directories only."""
    state = {}
    for label, root in {"installation": install, **external}.items():
        path = root if label == "installation" else root / "LANMinecraft"
        pending = [path] if path.is_dir() else []
        while pending:
            folder = pending.pop()
            if not ordinary(folder):
                raise RuntimeError("Reparse point in QA data")
            for item in folder.iterdir():
                info = item.lstat()
                if info.st_file_attributes & 0x400:
                    raise RuntimeError("Reparse point in QA data")
                if info.st_file_attributes & 0x10:
                    pending.append(item)
                else:
                    state[label, str(item.relative_to(root))] = info.st_size, info.st_mtime_ns
                    if len(state) > 100000:
                        raise RuntimeError("Snapshot cap reached")
    return state


def group(kind, access, path, install):
    permission = "write-capable" if access & MUTATING[kind] else "other"
    if not path:
        area = "unnamed"
    elif kind == "Key":
        if "lanminecraft" in path:
            area = "launcher-name"
        elif path.startswith("\\registry\\user\\"):
            area = "user"
        elif path.startswith("\\registry\\machine\\"):
            area = "machine"
        else:
            area = "other"
    elif str(install).casefold()[2:] + "\\" in path:
        area = "fixture-suffix"
    else:
        area = "elsewhere"
    return f"{kind}/{area}/{permission}"


def key_family(path):
    """Only fixed public categories. Never output a SID, a subkey or a value."""
    if not path:
        return "unnamed"
    if "lanminecraft" in path:
        return "launcher-name"
    if path.startswith("\\registry\\user\\") and len(path.split("\\")) == 4:
        return "user-root"
    for token, label in (
        (r"\microsoft\windows\currentversion\internet settings", "Windows-InternetSettings"),
        (r"\microsoft\windows\currentversion\explorer", "Windows-Explorer"),
        (r"\microsoft\ctf", "Windows-CTF"), (r"\microsoft\input", "Windows-Input"),
        (r"\microsoft\directx", "Windows-DirectX"), (r"\microsoft\windows", "Windows"),
        (r"\software\microsoft", "Microsoft"), (r"\control panel", "ControlPanel"),
        (r"\software\classes", "Classes"), (r"\software\valve", "Valve"),
        (r"\software\nvidia corporation", "NVIDIA"), (r"\software\amd", "AMD"),
        (r"\software", "Software"),
    ):
        if token + "\\" in path + "\\":
            return label
    return "other"


def stamp():
    buf = (D * 2)(8, 0)
    if not input_time(c.byref(buf)):
        raise c.WinError(c.get_last_error())
    return buf[1]


def subject(exe, seconds):
    mutex = open_mutex(0x100000, False, r"Local\LANMinecraft.SingleInstance")
    if mutex:
        close(mutex)
        raise RuntimeError("Another launcher is running")
    if c.get_last_error() != 2:
        raise c.WinError(c.get_last_error())
    options = subprocess.STARTUPINFO()
    options.dwFlags = subprocess.STARTF_USESHOWWINDOW
    options.wShowWindow = subprocess.SW_HIDE
    samples, incomplete, previous, missed = 0, 0, stamp(), Counter()
    touched, seen, peaks, writable = False, set(), Counter(), set()
    process = subprocess.Popen([str(exe)], cwd=exe.parent, startupinfo=options)
    try:
        deadline = time.monotonic() + 25
        hwnd = until = None
        while process.poll() is None:
            now = time.monotonic()
            if not hwnd and (hwnd := main_window(process.pid)):
                until = now + seconds
            latest = stamp()
            if hwnd and latest != previous and foreground() == hwnd:
                touched = True
                raise RuntimeError("User interaction. Leaving the window open.")
            previous = latest
            if hwnd and now >= until:
                break
            if now > deadline:
                raise RuntimeError("Timed out before observing the launcher")
            try:
                rows, missing = handles(int(process._handle))
            except OSError as error:
                missed[error.winerror] += 1
                time.sleep(.025)
                continue
            incomplete += missing
            samples += 1
            tally = Counter()
            for kind, access, path, _ in rows:
                category = group(kind, access, path, exe.parent)
                tally[category] += 1
                if kind == "Key" and access & MUTATING[kind]:
                    writable.add(f"{key_family(path)}:0x{access:x}")
                if path:
                    seen.add((category, path))
            peaks |= tally
            time.sleep(.025)
        modules = observed_modules(process)
        if process.poll() is not None or not hwnd or main_window(process.pid) != hwnd:
            raise RuntimeError("Lost QA window")
        if not post(hwnd, 0x10, 0, 0):
            raise c.WinError(c.get_last_error())
        code = process.wait(timeout=30)
        io = (c.c_uint64 * 6)()
        if not get_io(int(process._handle), io):
            raise c.WinError(c.get_last_error())
        return dict(pid=process.pid, exitCode=code, samples=samples, untypedEntries=incomplete, missed=missed,
                    distinctNamed=Counter(k for k, _ in seen), peakEntries=peaks, modules=modules,
                    writeCapableKeyGroups=sorted(writable),
                    ioWriteOps=io[1], ioWriteBytes=io[4])
    finally:
        if not touched and process.poll() is None:
            if hwnd := main_window(process.pid):
                post(hwnd, 0x10, 0, 0)
            try:
                process.wait(timeout=10)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait(timeout=10)


def observe(exe, sha, seconds):
    local = Path(os.environ["LOCALAPPDATA"])
    roots = {"local": local, "roaming": Path(os.environ["APPDATA"]),
             "low": local.parent / "LocalLow", "programdata": Path(os.environ["PROGRAMDATA"]),
             "temp": Path(os.environ["TEMP"])}
    if not all(path.is_dir() and path.resolve() == path and ordinary(path) for path in roots.values()):
        raise RuntimeError("Expected ordinary local profile roots")
    before, keys = snapshot(exe.parent, roots), settings()
    if any(s == "installation" and p.casefold().startswith("minecraft\\personal\\updates\\")
           and p.casefold().endswith((".exe", ".json")) for s, p in before):
        raise RuntimeError("Pending local update")
    watchers, issues, events = [], [], Counter()
    try:
        for label, folder in {"installation": exe.parent, **roots}.items():
            reader = Watch(label, folder, product_only=label != "installation")
            reader.start()
            watchers.append(reader)
            reader.ready.wait(1)
        time.sleep(.15)
        if digest(exe) != sha:
            raise RuntimeError("Subject changed")
        result = subject(exe, seconds)
        time.sleep(1)
    finally:
        for reader in watchers:
            reader.stop()
            events.update(reader.counts)
            if reader.issue:
                issues.append(f"{reader.label}-{reader.issue}")
    after, final_keys = snapshot(exe.parent, roots), settings()
    if digest(exe) != sha:
        raise RuntimeError("Subject changed")
    changes, recognized = Counter(), set()
    for key in set(before) | set(after):
        if before.get(key) != after.get(key):
            action = "created" if key not in before else "deleted" if key not in after else "changed"
            changes[f"{classify(*key)}/{action}"] += 1
            if key[0] == "installation" and Path(key[1]).name.lower() in {
                "settings.json", "window-placement.json", "logs.log", "bootstrap.log", "time.json",
                "changelog.md", "catalog.json", "pack-hashes.json", ".storage-layout.json",
            }:
                recognized.add(Path(key[1]).name.lower())
    result.update(events=events, changes=changes, recognized=sorted(recognized), issues=issues,
                  registryProbes=len(keys),
                  registryPresentBefore=sum(v is not None for v in keys.values()),
                  registryMetadataChanges=sum(keys[k] != final_keys[k] for k in keys))
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--sha256", required=True, type=str.lower)
    parser.add_argument("--observe", action="store_true")
    args = parser.parse_args()
    if c.windll.shell32.IsUserAnAdmin() or c.sizeof(Entry) != 136:
        parser.error("Expected an ordinary x64 session")
    run = BASE / "rust-migration"
    exe = run / "Лаунчер Rust" / "LANMinecraft.exe"
    if (not (run / "RUN.json").is_file() or not exe.is_file() or exe.resolve() != exe
            or not all(ordinary(p) for p in (exe, *exe.parents)) or digest(exe) != args.sha256):
        parser.error("Expected a registered isolated QA fixture with matching digest")
    if b"/releases/download/latest/" in exe.read_bytes():
        parser.error("Refusing an online updater")
    subprocess.run([sys.executable, str(PROJECT / "tools/workspace_storage.py"), "--check"],
                   check=True, stdout=subprocess.DEVNULL, cwd=PROJECT)
    print(json.dumps(dict(sha256=args.sha256, canary=canary(run), imports=imports(exe))), flush=True)
    if args.observe:
        print(json.dumps(observe(exe, args.sha256, 8), sort_keys=True), flush=True)


if __name__ == "__main__":
    main()
