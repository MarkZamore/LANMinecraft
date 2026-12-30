"""Small-sample Windows launcher timing. Explicit opt-in. No Play or input injection.
Requires psutil and pywin32 in the QA interpreter. Only use registered, isolated fixtures.
"""
from __future__ import annotations

import argparse
import ctypes as c
import hashlib
import json
from pathlib import Path
from statistics import median
import subprocess
import sys
import time

import psutil
import win32pdh as pdh

from audit_rust_portability import (
    BASE, PROJECT, SHA558, U, D, H, P, bind, close, digest, main_window,
    open_mutex, ordinary, post, w,
)

visible = bind(U, "IsWindowVisible", w.BOOL, H)
get_rect = bind(U, "GetWindowRect", w.BOOL, H, P)
get_dpi = bind(U, "GetDpiForWindow", w.UINT, H)
ping = bind(U, "SendMessageTimeoutW", P, H, w.UINT, w.WPARAM, w.LPARAM, w.UINT, w.UINT, P)
flush = bind(c.WinDLL("dwmapi"), "DwmFlush", c.c_long)
clock = time.perf_counter


def millis(t):
    return round(1000 * (clock() - t), 1)


def check(path):
    if not path.is_file() or path.resolve() != path or not all(ordinary(item) for item in [path, *path.parents]):
        raise RuntimeError("Unexpected path or reparse point")


def inventory(root):
    sizes = {}
    totals = 0
    identities = set()
    folders = [root / "Minecraft"]
    catalog = []
    while folders:
        folder = folders.pop()
        if not ordinary(folder):
            raise RuntimeError("Reparse point in installation")
        for item in folder.iterdir():
            if not ordinary(item):
                raise RuntimeError("Reparse point in installation")
            if item.is_dir():
                folders.append(item)
                continue
            rel = item.relative_to(root).parts
            if item.name.lower() == "catalog.json":
                catalog.append(digest(item))
            meta = item.stat()
            key = (meta.st_dev, meta.st_ino)
            if key not in identities:
                totals += meta.st_size
                identities.add(key)
            if rel[:3] == ("Minecraft", "Launcher", "Bootstrap"):
                sizes[rel[3]] = sizes.get(rel[3], 0) + meta.st_size
            if rel[:3] == ("Minecraft", "Personal", "Updates") and item.suffix.lower() in (".exe", ".json"):
                raise RuntimeError("Pending update in the fixture")
    return dict(bootstrap=sizes, minecraftUnique=totals, catalog=sorted(catalog))


def compare_libraries(a, b):
    # Limit inspection to public card data in the two QA installations.
    def snapshot(exe):
        folder = exe.parent / "Minecraft/Launcher/Library"
        target = folder / "catalog.json"
        check(target)
        catalog = json.loads(target.read_text(encoding="utf-8-sig"))
        files = {}
        for item in folder.glob("*.json"):
            if len(item.stem) != 64 or any(ch not in "0123456789abcdef" for ch in item.stem.lower()):
                continue
            check(item)
            card = json.loads(item.read_text(encoding="utf-8-sig"))
            canonical = json.dumps(card, sort_keys=True, separators=(",", ":"))
            files[item.stem] = hashlib.sha256(canonical.encode("utf-8")).hexdigest()
        history = catalog.get("sourceHistory") or []
        unique = {json.dumps(row, sort_keys=True) for row in history}
        launch = folder / "Launch"
        cached = []
        if launch.exists() and ordinary(launch):
            for item in launch.glob("*.json"):
                check(item)
                cached.append(item.stat().st_size)
        return catalog, files, dict(packCount=len(catalog["packs"]), cards=len(files),
                                    history=len(history), uniqueHistory=len(unique),
                                    launchFiles=len(cached), launchBytes=sum(cached))

    x, cards_a, report_a = snapshot(a)
    y, cards_b, report_b = snapshot(b)
    return dict(reference=report_a, rust=report_b, equalCards=cards_a == cards_b,
                differingFields=sorted(k for k in set(x) | set(y) if x.get(k) != y.get(k)))


class Gpu:
    def __init__(self):
        self.issue = None
        self.query = None
        self.engine = []
        self.shared = []
        self.dedicated = []
        try:
            self.query = pdh.OpenQuery()
            self.handles = [
                pdh.AddEnglishCounter(self.query, path) for path in (
                    r"\GPU Engine(*)\Utilization Percentage",
                    r"\GPU Process Memory(*)\Shared Usage",
                    r"\GPU Process Memory(*)\Dedicated Usage",
                )
            ]
            pdh.CollectQueryData(self.query)
        except pdh.error as error:
            self.issue = error.args[0]

    def sample(self, pid):
        if self.issue is not None:
            return
        try:
            pdh.CollectQueryData(self.query)
            for handle, target in zip(self.handles, (self.engine, self.shared, self.dedicated)):
                data = pdh.GetFormattedCounterArray(handle, pdh.PDH_FMT_DOUBLE)
                values = [v for name, v in data.items() if name.startswith(f"pid_{pid}_")]
                if values:
                    # A max across engines avoids summing concurrent 3D/copy/compute activity.
                    target.append(max(values) if target is self.engine else sum(values))
        except pdh.error as error:
            self.issue = error.args[0]

    def summary(self):
        return dict(pdhError=self.issue, samples=len(self.engine),
                    busiestMedian=round(median(self.engine), 4) if self.engine else None,
                    busiestPeak=round(max(self.engine), 4) if self.engine else None,
                    sharedPeak=max(self.shared, default=None), dedicatedPeak=max(self.dedicated, default=None))

    def close(self):
        if self.query is not None:
            pdh.CloseQuery(self.query)


def cpu(process):
    values = process.cpu_times()
    return round(values.user + values.system, 4)


show_async = bind(U, "ShowWindowAsync", w.BOOL, H, c.c_int)
iconic = bind(U, "IsIconic", w.BOOL, H)
foreground = bind(U, "GetForegroundWindow", H)
input_time = bind(U, "GetLastInputInfo", w.BOOL, P)


def input_stamp():
    state = (D * 2)(8, 0)
    if not input_time(c.byref(state)):
        raise c.WinError(c.get_last_error())
    return state[1]


class UserActive(Exception):
    pass


def wait_quietly(hwnd, seconds):
    until = clock() + seconds
    previous = input_stamp()
    while clock() < until:
        time.sleep(max(0, min(.05, until - clock())))
        current = input_stamp()
        if current != previous and foreground() == hwnd:
            raise UserActive("The user is interacting with the measured window. Leaving it open.")
        previous = current


def owned(process, hwnd):
    if not process.is_running() or main_window(process.pid) != hwnd:
        raise RuntimeError("Lost the original measured window")


def stay(process, hwnd, minimized, duration, action=None):
    gpu = Gpu()
    first = cpu(process)
    since = clock()
    ticks, rss, private, threads, background, messages = [], [], [], [], [], []
    psutil.cpu_percent()
    try:
        for second in range(1, duration + 1):
            wait_quietly(hwnd, max(0, since + second - clock()))
            owned(process, hwnd)
            if bool(iconic(hwnd)) != minimized:
                raise UserActive("Unexpected window state. Leaving the launcher open.")
            start = clock()
            if not ping(hwnd, 0, 0, 0, 2, 3000, None):
                raise RuntimeError("Main window unresponsive")
            messages.append(millis(start))
            ticks.append(cpu(process))
            memory = process.memory_info()
            rss.append(memory.rss)
            private.append(memory.private)
            threads.append(process.num_threads())
            background.append(psutil.cpu_percent())
            gpu.sample(process.pid)
            if action is not None and action.poll() is not None:
                break
        elapsed = clock() - since
        return dict(seconds=round(elapsed, 2), cpu=round(ticks[-1] - first, 4),
                    cpuOneCore=round((ticks[-1] - first) * 100 / elapsed, 3),
                    cpuHost=median(background), pingMedian=round(median(messages), 2),
                    pingMax=max(messages), gpu=gpu.summary(), rss=median(rss),
                    private=median(private), threads=max(threads))
    finally:
        gpu.close()


def exercise_library(process, exe, hwnd, start, label):
    owned(process, hwnd)
    window = w.RECT()
    get_rect(hwnd, c.byref(window))
    # Let the startup jobs finish. Cap the wait and retain the condition as evidence.
    end = start + 75
    last = cpu(process)
    quiet = 0
    stamp = clock()
    while clock() < end:
        wait_quietly(hwnd, 1)
        current = cpu(process)
        delta = (current - last) / (clock() - stamp)
        quiet = quiet + 1 if delta < .05 else 0
        if quiet >= 4 and clock() - start >= 35:
            break
        last, stamp = current, clock()
    print(json.dumps(dict(label=label, pid=process.pid, settled=quiet >= 4,
                          prelude=millis(start), dpi=get_dpi(hwnd),
                          rect=[window.right - window.left, window.bottom - window.top])), flush=True)
    print(json.dumps(dict(label=label, idle=stay(process, hwnd, False, 12))), flush=True)
    path = PROJECT / "tools/Measure-LibraryActions.ps1"
    args = ["pwsh", "-NoProfile", "-NoLogo", "-NonInteractive", "-MTA", "-File",
            str(path), "-SubjectId", str(process.pid), "-Window", str(hwnd), "-Executable", str(exe)]
    action = subprocess.Popen(args, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                              creationflags=subprocess.CREATE_NO_WINDOW)
    try:
        library = stay(process, hwnd, False, 45, action)
        stdout, stderr = action.communicate(timeout=2)
        if action.returncode:
            raise RuntimeError(stderr.decode("utf-8", "replace")[:1800])
        print(json.dumps(dict(label=label, navigation=library,
                              actions=json.loads(stdout.decode("utf-8-sig")))), flush=True)
    finally:
        if action.poll() is None:
            action.kill()
            action.wait(timeout=10)
    owned(process, hwnd)
    show_async(hwnd, 7)  # SW_SHOWMINNOACTIVE
    wait_quietly(hwnd, 1)
    print(json.dumps(dict(label=label, minimized=stay(process, hwnd, True, 12))), flush=True)
    owned(process, hwnd)
    show_async(hwnd, 4)  # SW_SHOWNOACTIVATE
    until = clock() + 5
    while iconic(hwnd) and clock() < until:
        wait_quietly(hwnd, .02)
    if iconic(hwnd):
        raise RuntimeError("Unable to restore the measured window")
    wait_quietly(hwnd, .5)
    print(json.dumps(dict(label=label, after=inventory(exe.parent))), flush=True)


def module_sample(process, exe):
    """Check the child we created. Do not log unrelated module names or paths."""
    import win32api
    import win32con
    import win32process

    if Path(process.exe()).resolve() != exe or not process.is_running():
        raise RuntimeError("Module sample lost its subject")
    handle = win32api.OpenProcess(
        win32con.PROCESS_QUERY_INFORMATION | win32con.PROCESS_VM_READ, False, process.pid
    )
    try:
        loaded = {Path(win32process.GetModuleFileNameEx(handle, h)).name.lower()
                  for h in win32process.EnumProcessModules(handle)}
    finally:
        handle.Close()
    if exe.name.lower() not in loaded or not process.is_running():
        raise RuntimeError("Unexpected module snapshot")
    probes = {
        "managed": ("hostfxr", "hostpolicy", "mscoree", "coreclr", "clr.", "wpfgfx",
                    "presentationframework", "presentationcore", "system.private.corelib"),
        "browser": ("webview2", "msedgewebview2", "embeddedbrowserwebview", "libcef", "chrome."),
        "runtime": ("vcruntime", "msvcp14", "concrt14", "ucrtbase."),
        "render": ("d2d1.", "dwrite.", "windowscodecs.", "dwmapi."),
        "steam": ("steam_api64.",),
    }
    return dict(count=len(loaded), **{
        group: sorted({prefix for prefix in prefixes if any(s.startswith(prefix) for s in loaded)})
        for group, prefixes in probes.items()
    })


def trial(exe, expected, label, library=False, modules=False):
    check(exe)
    if digest(exe) != expected:
        raise RuntimeError("EXE changed")
    if expected != SHA558 and b"/releases/download/latest/" in exe.read_bytes():
        raise RuntimeError("Refusing to run an online self-updating development executable")
    mutex = open_mutex(0x100000, False, "Local\\LANMinecraft.SingleInstance")
    if mutex:
        close(mutex)
        raise RuntimeError("Launcher already active")
    if c.get_last_error() != 2:
        raise c.WinError(c.get_last_error())
    before = inventory(exe.parent)
    print(json.dumps(dict(label=label, sha=expected, exe=exe.stat().st_size, **before)), flush=True)
    gpu = Gpu()
    si = subprocess.STARTUPINFO()
    si.dwFlags = subprocess.STARTF_USESHOWWINDOW
    si.wShowWindow = 4  # Real visible GUI, request no activation.
    p = None
    leave_open = False
    free = psutil.virtual_memory().available
    psutil.cpu_percent()
    try:
        start = clock()
        p = subprocess.Popen([str(exe)], cwd=exe.parent, startupinfo=si)
        created = millis(start)
        process = psutil.Process(p.pid)
        until = start + 30
        while True:
            hwnd = main_window(p.pid)
            if hwnd and visible(hwnd):
                break
            if p.poll() is not None or clock() > until:
                raise RuntimeError("No visible window")
            time.sleep(.005)
        window = millis(start)
        if flush() < 0:
            raise RuntimeError("DwmFlush failed")
        frame = millis(start)
        # WM_NULL tests only whether Windows can dispatch a synchronous message.
        if not ping(hwnd, 0, 0, 0, 2, 3000, None):
            raise RuntimeError("Main window not responding")
        responsive = millis(start)
        if library:
            try:
                exercise_library(process, exe, hwnd, start, label)
            except UserActive:
                leave_open = True
                raise
            finally:
                if not leave_open:
                    owned(process, hwnd)
                    if not post(hwnd, 0x0010, 0, 0) or p.wait(timeout=30) != 0:
                        raise RuntimeError("Subject failed to close")
                    if digest(exe) != expected:
                        raise RuntimeError("Unexpected replacement")
            print(json.dumps(dict(label=label, closed=True)), flush=True)
            return
        rect = w.RECT()
        get_rect(hwnd, c.byref(rect))
        dpi = get_dpi(hwnd)
        cpu_first = cpu(process)
        ticks, rss, private, threads, tree, background = [], [], [], [], [], []
        for i in range(19):
            time.sleep(max(0, start + 1 + i - clock()))
            ticks.append((clock(), cpu(process)))
            info = process.memory_info()
            rss.append(info.rss)
            private.append(info.private)
            threads.append(process.num_threads())
            tree.append(1 + len(process.children(recursive=True)))
            background.append(psutil.cpu_percent())
            gpu.sample(p.pid)
        if main_window(p.pid) != hwnd:
            raise RuntimeError("Lost main window")
        if modules:
            print(json.dumps(dict(label=label, modules=module_sample(process, exe))), flush=True)
        closing = clock()
        if not post(hwnd, 0x0010, 0, 0):
            raise RuntimeError("WM_CLOSE failed")
        while visible(hwnd) and p.poll() is None and clock() - closing < 15:
            time.sleep(.005)
        hidden = millis(closing)
        if p.wait(timeout=30) != 0:
            raise RuntimeError("Subject failed")
        exited = millis(closing)
        if digest(exe) != expected:
            raise RuntimeError("Unexpected replacement")
        tail = (ticks[-1][1] - ticks[-10][1]) / (ticks[-1][0] - ticks[-10][0])
        print(json.dumps(dict(label=label, pid=p.pid, available=free, cpuHost=round(median(background), 2),
                              dpi=dpi, rect=[rect.right - rect.left, rect.bottom - rect.top],
                              process=created, visible=window, dwm=frame, ping=responsive,
                              cpuFirst=cpu_first, cpu19=ticks[-1][1], cpuTailPctOneCore=round(tail * 100, 3),
                              threads=[int(median(threads[-9:])), max(threads)], tree=max(tree),
                              rss=[int(median(rss[-9:])), info.peak_wset],
                              private=[int(median(private[-9:])), max(private)],
                              commit=[info.pagefile, info.peak_pagefile], gpu=gpu.summary(),
                              close=hidden, exit=exited)), flush=True)
    finally:
        if p and p.poll() is None and not leave_open:
            p.kill()
            p.wait(timeout=10)
        gpu.close()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--task", default="rust-migration")
    parser.add_argument("--sequence", choices=("AA", "ABBA", "A", "B", "CACHE"), required=True)
    parser.add_argument("--library", action="store_true")
    parser.add_argument("--modules", action="store_true", help="Inspect loaded modules after 19 seconds")
    parser.add_argument("--rust-sha", help="Verified non-updating executable SHA in the Rust fixture")
    args = parser.parse_args()
    if args.modules and (args.library or args.sequence == "CACHE"):
        parser.error("--modules requires a timed launcher run without --library")
    if not args.task or not all(ch.isalnum() or ch in "_-" for ch in args.task):
        parser.error("Invalid task")
    base = BASE / args.task
    check(base / "RUN.json")
    if c.windll.shell32.IsUserAnAdmin():
        parser.error("Run without elevation")
    subprocess.run([sys.executable, str(PROJECT / "tools/workspace_storage.py"), "--check"],
                   check=True, stdout=subprocess.DEVNULL, cwd=PROJECT)
    U.SetProcessDpiAwarenessContext(P(-4))
    a = base / "reference/LANMinecraft.exe"
    b = base / "Лаунчер Rust/LANMinecraft.exe"
    if args.sequence == "CACHE":
        print(json.dumps(compare_libraries(a, b)))
        return
    if "B" in args.sequence and args.library:
        check(b)
        bhash = (args.rust_sha or "").lower()
        if not bhash or bhash != digest(b):
            parser.error("Provide the exact non-updating build SHA")
    elif "B" in args.sequence:
        optimized = base / "target/x86_64-pc-windows-msvc/release/LANMinecraft.exe"
        check(optimized)
        bhash = digest(optimized)
        check(b)
        if digest(b) != bhash or (args.rust_sha and args.rust_sha.lower() != bhash):
            parser.error("Stage the exact verified optimized binary in the Rust fixture first")
    for i, label in enumerate(args.sequence, 1):
        if i > 1:
            time.sleep(11)
        trial(a if label == "A" else b, SHA558 if label == "A" else bhash,
              f"{args.sequence}-{i}", args.library, args.modules)


if __name__ == "__main__":
    main()
