"""Win32 ownership for the desktop QA run. No global input or desktop switching."""
from __future__ import annotations

import ctypes as c
from ctypes import wintypes as w
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
import os
import subprocess
import uuid

import win32api
import win32con
import win32event
import win32gui
import win32job
import win32process


class QAError(RuntimeError):
    """A fixed diagnosis safe to share without a traceback."""


def require(value, reason):
    if not value:
        raise QAError(reason)


user = c.WinDLL("user32", use_last_error=True)
kernel = c.WinDLL("kernel32", use_last_error=True)
user.CreateDesktopW.argtypes = (w.LPCWSTR, w.LPCWSTR, c.c_void_p, w.DWORD, w.DWORD, c.c_void_p)
user.CreateDesktopW.restype = w.HANDLE
user.SetThreadDesktop.argtypes = user.CloseDesktop.argtypes = (w.HANDLE,)
kernel.GetProcessTimes.argtypes = (w.HANDLE,) + (c.POINTER(c.c_uint64),) * 4
kernel.QueryUnbiasedInterruptTime.argtypes = (c.POINTER(c.c_uint64),)
kernel.QueryFullProcessImageNameW.argtypes = (w.HANDLE, w.DWORD, w.LPWSTR, c.POINTER(w.DWORD))
kernel.QueryInformationJobObject.argtypes = (w.HANDLE, w.DWORD, c.c_void_p, w.DWORD, c.c_void_p)


def clock():
    """Same sleep-excluding 100 ns clock as lm_bootstrap::playtime."""
    now = c.c_uint64()
    require(kernel.QueryUnbiasedInterruptTime(c.byref(now)), "clock")
    return now.value


def image(handle):
    buf = c.create_unicode_buffer(32768)
    n = w.DWORD(len(buf))
    require(kernel.QueryFullProcessImageNameW(int(handle), 0, buf, c.byref(n)), "image path")
    return Path(buf.value)


class Process:
    def __init__(self, group, pid, handle, executable):
        self.group, self.pid, self.handle = group, pid, handle
        self.exe = executable
        group.handles.append(handle)
        self.check()
        times = [c.c_uint64() for _ in range(4)]
        require(kernel.GetProcessTimes(int(handle), *(c.byref(t) for t in times)), "birth")
        self.birth = times[0].value

    def check(self):
        require(win32event.WaitForSingleObject(self.handle, 0) == win32event.WAIT_TIMEOUT,
                "early exit")
        require(win32job.IsProcessInJob(self.handle, self.group.job)
                and image(self.handle) == self.exe, "process identity")

    def exit(self, seconds):
        require(win32event.WaitForSingleObject(self.handle, seconds * 1000) == win32event.WAIT_OBJECT_0,
                "process timeout")
        code = win32process.GetExitCodeProcess(self.handle)
        require(code == 0, f"exit {code}")

    def window(self, cls, visible=True):
        self.check()
        found = []

        def visit(hwnd, _):
            if (win32process.GetWindowThreadProcessId(hwnd)[1] == self.pid
                    and win32gui.GetClassName(hwnd) == cls
                    and bool(win32gui.IsWindowVisible(hwnd)) == visible):
                found.append(hwnd)
            return True

        # EnumWindows only sees the QA thread's non-input desktop.
        win32gui.EnumWindows(visit, None)
        require(len(found) <= 1, "ambiguous window")
        return found[0] if found else None

    def close_window(self, hwnd, cls):
        require(hwnd and self.window(cls) == hwnd, "window changed")
        self.check()
        require(win32process.GetWindowThreadProcessId(hwnd)[1] == self.pid
                and win32gui.GetClassName(hwnd) == cls, "wrong close target")
        win32gui.PostMessage(hwnd, win32con.WM_CLOSE, 0, 0)


class Group:
    def __init__(self):
        self.name = "LanMcQA" + uuid.uuid4().hex
        self.handles = []
        self.job = win32job.CreateJobObject(None, "Local\\" + self.name)
        require(win32api.GetLastError() != 183, "job already exists")

    def pids(self):
        class Members(c.Structure):
            _fields_ = [("assigned", w.DWORD), ("count", w.DWORD), ("ids", c.c_size_t * 64)]

        info = Members()
        require(kernel.QueryInformationJobObject(int(self.job), win32job.JobObjectBasicProcessIdList,
                                                 c.byref(info), c.sizeof(info), None)
                and info.count <= len(info.ids), "job enumeration")
        return set(info.ids[:info.count])

    def attach(self, pid, executable):
        require(pid in self.pids(), "outside job")
        handle = win32api.OpenProcess(win32con.PROCESS_QUERY_LIMITED_INFORMATION
                                      | win32con.SYNCHRONIZE, False, pid)
        return Process(self, pid, handle, executable)

    def spawn(self, executable, cwd, *args):
        env = {key: val for key, val in os.environ.items()
               if not key.upper().startswith(("LANMINECRAFT_", "LM_", "COR_", "CORECLR_"))
               and key.upper() not in {"JAVA_TOOL_OPTIONS", "JDK_JAVA_OPTIONS", "_JAVA_OPTIONS"}}
        info = win32process.STARTUPINFO()
        info.lpDesktop = "WinSta0\\" + self.name
        flags = (win32process.CREATE_SUSPENDED | win32process.CREATE_NO_WINDOW
                 | win32process.CREATE_UNICODE_ENVIRONMENT)
        command = subprocess.list2cmdline([str(executable), *map(str, args)])
        handle, thread, pid, _ = win32process.CreateProcess(
            str(executable), command, None, None, False, flags, env, str(cwd), info)
        try:
            try:
                win32job.AssignProcessToJobObject(self.job, handle)
            except Exception:
                # The never-resumed child has not yet become part of the job.
                win32process.TerminateProcess(handle, 125)
                handle.Close()
                raise
            child = Process(self, pid, handle, executable)
            require(win32process.ResumeThread(thread) == 1, "resume")
            return child
        finally:
            thread.Close()

    def exercise(self, action):
        limits = win32job.JobObjectExtendedLimitInformation
        cfg = win32job.QueryInformationJobObject(self.job, limits)
        cfg["BasicLimitInformation"]["LimitFlags"] |= win32job.JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
        win32job.SetInformationJobObject(self.job, limits, cfg)
        desktop = user.CreateDesktopW(self.name, None, None, 0, 0x10000000, None)
        require(desktop, "private desktop")

        def worker():
            # Only this new thread is attached. Never call SwitchDesktop or
            # fall back to the interactive desktop if attachment is denied.
            require(user.SetThreadDesktop(desktop), "private thread desktop")
            return action(self)

        try:
            with ThreadPoolExecutor(max_workers=1) as pool:
                return pool.submit(worker).result()
        finally:
            self.job.Close()
            for handle in self.handles:
                handle.Close()
            user.CloseDesktop(desktop)
