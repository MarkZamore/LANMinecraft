"""Compare two isolated launcher windows. Never read the desktop or save user text."""
import argparse
import ctypes
import json
from pathlib import Path
import subprocess
import time

from PIL import Image, ImageChops, ImageStat
import win32con
import win32gui as gui
import win32process
import win32ui

from baseline import require, safe_run_dir, sha, write_json

user = ctypes.windll.user32


def window(pid):
    handles = []

    def check(hwnd, _):
        if (win32process.GetWindowThreadProcessId(hwnd)[1] == pid and gui.IsWindowVisible(hwnd)
                and gui.GetWindowText(hwnd) == "LANMinecraft"
                and gui.GetWindowLong(hwnd, win32con.GWL_STYLE) & win32con.WS_THICKFRAME):
            handles.append(hwnd)
        return True

    gui.EnumWindows(check, None)
    return handles[0] if len(handles) == 1 else None


def capture(hwnd):
    _, _, width, height = gui.GetClientRect(hwnd)
    require(0 < width <= 8192 and 0 < height <= 8192, "Invalid client rectangle.")
    source = gui.GetDC(hwnd)
    dc = win32ui.CreateDCFromHandle(source)
    memory = dc.CreateCompatibleDC()
    bitmap = win32ui.CreateBitmap()
    try:
        bitmap.CreateCompatibleBitmap(dc, width, height)
        memory.SelectObject(bitmap)
        # PW_CLIENTONLY | PW_RENDERFULLCONTENT. Never fall back to desktop BitBlt.
        require(user.PrintWindow(ctypes.c_void_p(hwnd), ctypes.c_void_p(memory.GetSafeHdc()), 3),
                "PrintWindow failed.")
        image = Image.frombytes("RGB", (width, height), bitmap.GetBitmapBits(True), "raw", "BGRX")
        require(max(hi - lo for lo, hi in image.getextrema()) > 50, "No rendered image.")
        return image
    finally:
        memory.DeleteDC()
        gui.DeleteObject(bitmap.GetHandle())
        gui.ReleaseDC(hwnd, source)


def launch(folder):
    exe = safe_run_dir(folder / "LANMinecraft.exe")
    require(exe.is_file(), "Missing QA executable.")
    require((safe_run_dir(folder / "Minecraft")).is_dir(), "Expected existing isolated Minecraft tree.")
    start = subprocess.STARTUPINFO()
    start.dwFlags = subprocess.STARTF_USESHOWWINDOW
    start.wShowWindow = win32con.SW_SHOWNOACTIVATE
    proc = subprocess.Popen([exe], cwd=folder, startupinfo=start)
    try:
        deadline = time.monotonic() + 45
        while True:
            require(proc.poll() is None, "Launcher exited before capture.")
            hwnd = window(proc.pid)
            if hwnd:
                break
            require(time.monotonic() < deadline, "Main window was not found.")
            time.sleep(0.1)
        time.sleep(7)
        require(window(proc.pid) == hwnd, "Unexpected window change.")
        dpi = user.GetDpiForWindow(ctypes.c_void_p(hwnd))
        before = gui.GetWindowRect(hwnd)
        image = capture(hwnd)
        return image, {"sha256": sha(exe), "dpi": dpi,
                       "outer": [before[2] - before[0], before[3] - before[1]],
                       "client": image.size}
    finally:
        if proc.poll() is None:
            own = window(proc.pid)
            if own:
                gui.PostMessage(own, win32con.WM_CLOSE, 0, 0)
            try:
                proc.wait(timeout=20)
            except subprocess.TimeoutExpired:
                proc.terminate()
                proc.wait(timeout=5)
                raise


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("reference", type=Path)
    parser.add_argument("candidate", type=Path)
    parser.add_argument("report", type=Path)
    args = parser.parse_args()
    output = safe_run_dir(args.report)
    require(not output.exists(), "Refusing to replace an earlier report.")
    require(args.reference.resolve() != args.candidate.resolve(), "Separate test runs are required.")
    user.SetProcessDpiAwarenessContext(ctypes.c_void_p(-4))
    a, old = launch(args.reference)
    b, new = launch(args.candidate)
    metrics = {"reference": old, "candidate": new}
    if a.size == b.size and old["dpi"] == new["dpi"]:
        red, green, blue = ImageChops.difference(a, b).split()
        hist = ImageChops.lighter(red, ImageChops.lighter(green, blue)).histogram()
        metrics.update(changedPixels=sum(hist[1:]), totalPixels=sum(hist),
                       meanMaxDelta=sum(i * n for i, n in enumerate(hist)) / sum(hist))
        scale = old["dpi"] / 96
        width, height = a.width / scale, a.height / scale
        side = 48 + (width - 72) * 2 / 3
        regions = {
            "play": (24, 24, 310, 68),
            "library": (320, 24, side - 24, 68),
            "name": (24, 84, side - 24, 128),
            "pack": (24, 136, side - 24, 180),
            "controls": (24, 188, side - 24, 232),
            "sections": (24, 248, side - 24, height - 104),
            "update": (24, height - 88, side - 24, height - 52),
            "title": (side, 24, width - 24, 80),
            "history": (side, 88, width - 24, height - 52),
            "footer": (24, height - 44, width - 24, height - 24),
        }
        metrics["regions"] = {}
        for key, region in regions.items():
            left, top, right, bottom = [round(v * scale) for v in region]
            crop = a.crop((left, top, right, bottom))
            offsets = {}
            for dx in range(-2, 3):
                for dy in range(-4, 5):
                    candidate = b.crop((left - dx, top - dy, right - dx, bottom - dy))
                    diff = ImageChops.difference(crop, candidate)
                    offsets[dx, dy] = round(sum(ImageStat.Stat(diff).mean) / 3, 4)
            best = min(offsets, key=offsets.get)
            metrics["regions"][key] = {"rgb": offsets[0, 0], "bestShift": best, "shifted": offsets[best]}
    write_json(output, metrics)
    print(json.dumps(metrics))


if __name__ == "__main__":
    main()
