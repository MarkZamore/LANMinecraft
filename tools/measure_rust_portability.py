"""Small-sample Windows launcher timing. Explicit opt-in. No Play or input injection.
Requires psutil and pywin32 in the QA interpreter. Only use registered, isolated fixtures.
"""
from __future__ import annotations

import argparse
import ctypes as c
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


def trial(exe, expected, label):
    check(exe)
    if digest(exe) != expected:
        raise RuntimeError("EXE changed")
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
        if p and p.poll() is None:
            p.kill()
            p.wait(timeout=10)
        gpu.close()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--task", default="rust-migration")
    parser.add_argument("--sequence", choices=("AA", "ABBA"), required=True)
    args = parser.parse_args()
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
    if "B" in args.sequence:
        optimized = base / "target/x86_64-pc-windows-msvc/release/LANMinecraft.exe"
        check(optimized)
        bhash = digest(optimized)
    for i, label in enumerate(args.sequence, 1):
        if i > 1:
            time.sleep(11)
        trial(a if label == "A" else b, SHA558 if label == "A" else bhash, f"{args.sequence}-{i}")


if __name__ == "__main__":
    main()
