"""Checks on the private desktop only. No system input or desktop screenshots."""
import ctypes as c
from ctypes import wintypes as w
import hashlib
import math
import struct
from threading import Timer

import win32api
import win32con
import win32gui
import win32job
from PIL import Image

from isolated import require, user


user.GetDpiForWindow.argtypes = user.IsZoomed.argtypes = (w.HWND,)
user.SetThreadDpiAwarenessContext.argtypes = (w.HANDLE,)
user.SetThreadDpiAwarenessContext.restype = w.HANDLE
user.SendMessageTimeoutW.argtypes = (w.HWND, w.UINT, w.WPARAM, w.LPARAM, w.UINT, w.UINT,
                                      c.POINTER(c.c_size_t))
user.SendMessageTimeoutW.restype = w.LPARAM
user.PrintWindow.argtypes = (w.HWND, w.HDC, w.UINT)
gdi = c.WinDLL("gdi32")
gdi.CreateDIBSection.argtypes = (w.HDC, c.c_void_p, w.UINT, c.POINTER(c.c_void_p), w.HANDLE, w.DWORD)
gdi.CreateDIBSection.restype = w.HANDLE


def size(bounds):
    left, top, right, bottom = bounds
    return right - left, bottom - top


def target_rect(original, work, dpi):
    """Keep the resize entirely in the work area, including negative origins."""
    width, height = size(work)
    minimum = (math.ceil(820*dpi/96), math.ceil(560*dpi/96))
    require(width >= minimum[0] and height >= minimum[1], "monitor below minimum")
    candidate = (min(width, minimum[0] + round(96*dpi/96)),
                 min(height, minimum[1] + round(64*dpi/96)))
    if candidate == size(original):
        candidate = minimum
    require(candidate != size(original), "no room to resize")
    x = work[0] + (width - candidate[0]) // 2
    y = work[1] + (height - candidate[1]) // 2
    return x, y, x + candidate[0], y + candidate[1]


def placement_matches(data, rect, monitor, work):
    expected = tuple(value + monitor[i % 2] - work[i % 2] for i, value in enumerate(rect))
    return (data.get("cacheGeneration") == 1 and data.get("maximized") is False
            and tuple(data.get(k) for k in ("left", "top", "right", "bottom")) == expected)


def summary(rgb):
    spread = max(hi - lo for lo, hi in rgb.getextrema())
    # A successful PrintWindow call can still return an unrendered D2D surface.
    if spread <= 50 or rgb.getcolors(32) is not None:
        return {"captured": False, "reason": "blank"}
    return {"captured": True, "client": rgb.size, "maxRange": spread,
            "rgbSha256": hashlib.sha256(rgb.tobytes()).hexdigest()}


def capture(hwnd):
    width, height = size(win32gui.GetClientRect(hwnd))
    require(0 < width <= 8192 and 0 < height <= 8192 and width * height <= 16_000_000,
            "invalid client size")
    # Write the client to a freshly zeroed memory bitmap. Never read a screen DC.
    dc = win32gui.CreateCompatibleDC(0)
    dib = prior = None
    try:
        header = struct.pack("<IiiHHIIiiII", 40, width, -height, 1, 32, 0, 0, 0, 0, 0, 0)
        address = c.c_void_p()
        dib = gdi.CreateDIBSection(dc, header, 0, c.byref(address), None, 0)
        require(dib and address.value, "DIB allocation")
        prior = win32gui.SelectObject(dc, dib)
        count = width * height * 4
        c.memset(address.value, 0, count)
        if not user.PrintWindow(hwnd, dc, 3):  # PW_CLIENTONLY | PW_RENDERFULLCONTENT
            return {"captured": False, "reason": "PrintWindow"}
        gdi.GdiFlush()
        pixels = c.string_at(address.value, count)
        return summary(Image.frombytes("RGB", (width, height), pixels, "raw", "BGRX"))
    finally:
        if prior:
            win32gui.SelectObject(dc, prior)
        if dib:
            win32gui.DeleteObject(dib)
        win32gui.DeleteDC(dc)


def exercise(group, sha, play):
    def owned():
        require(app.window(play.MAIN) == hwnd and not play.session(), "changed window or game")
        return hwnd

    def zoom(maximize):
        cmd = win32con.SC_MAXIMIZE if maximize else win32con.SC_RESTORE
        result = c.c_size_t()
        require(user.SendMessageTimeoutW(owned(), win32con.WM_SYSCOMMAND, cmd, 0,
                                         0x23, 5000, c.byref(result)), "system command timeout")
        play.wait(5, lambda: bool(user.IsZoomed(owned())) == maximize, "unexpected zoom state")

    def resize(rect):
        win32gui.SetWindowPos(owned(), 0, rect[0], rect[1], *size(rect),
                              win32con.SWP_NOACTIVATE | win32con.SWP_NOZORDER | 0x4000)
        play.wait(5, lambda: win32gui.GetWindowRect(owned()) == rect, "resize failed")

    context = user.SetThreadDpiAwarenessContext(-4)
    require(context, "PerMonitorV2")
    try:
        app, hwnd = play.open_launcher(group, sha)
        play.button(app, hwnd, sha, "Idle")
        style = win32gui.GetWindowLong(owned(), win32con.GWL_STYLE)
        flags = win32con.WS_THICKFRAME | win32con.WS_MAXIMIZEBOX
        require(style & flags == flags, "missing native frame styles")
        was_max = bool(user.IsZoomed(owned()))
        if was_max:
            zoom(False)
        original = win32gui.GetWindowRect(owned())
        monitor = win32api.GetMonitorInfo(win32api.MonitorFromWindow(hwnd, 2))
        dpi = user.GetDpiForWindow(owned())
        require(dpi > 0, "window DPI")
        target = target_rect(original, monitor["Work"], dpi)
        resize(target)
        zoom(True)
        maximum = win32gui.GetWindowRect(owned())
        zoom(False)
        play.wait(5, lambda: win32gui.GetWindowRect(owned()) == target, "restore size")
        play.button(app, hwnd, sha, "Idle")
        # PrintWindow is synchronous and has no timeout argument. On a hang
        # only this window-only job can be terminated, never a user's window.
        timer = Timer(15, win32job.TerminateJobObject, args=(group.job, 124))
        timer.start()
        try:
            image = capture(owned())
        finally:
            timer.cancel()
            timer.join()
        app.close_window(hwnd, play.MAIN)
        app.exit(45)
        saved = play.document(play.PERSONAL / "window-placement.json")
        require(placement_matches(saved, target, monitor["Monitor"], monitor["Work"]),
                "saved workspace rectangle")
        app, hwnd = play.open_launcher(group, sha)
        play.button(app, hwnd, sha, "Idle")
        require(not user.IsZoomed(owned()) and win32gui.GetWindowRect(hwnd) == target,
                "reopened placement")
        resize(original)
        if was_max:
            zoom(True)
        app.close_window(hwnd, play.MAIN)
        app.exit(45)
        play.wait(5, lambda: not group.pids(), "unfinished window test")
        play.preflight(sha)
        return dict(launcherSha256=sha, playInvocations=0, dpi=dpi, thickFrame=True,
                    maximizeBox=True, initial=size(original), resized=size(target),
                    maximized=size(maximum), restored=True, reopened=True, printWindow=image)
    finally:
        user.SetThreadDpiAwarenessContext(context)
