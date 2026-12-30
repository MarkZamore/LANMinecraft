"""No launcher, games, Steam or UIA actions. Only isolated console children."""
from pathlib import Path
import sys
import unittest
from unittest.mock import patch

import win32api
import win32con
import win32event

import play
from isolated import Group, clock


class Contract(unittest.TestCase):
    def test_frame_geometry(self):
        import frame
        for dpi in (96, 120, 144, 192):
            work = (-2880, 40, 0, 1800)
            monitor = (-2880, 0, 0, 1800)
            rect = frame.target_rect((-2800, 100, -1980, 660), work, dpi)
            self.assertTrue(work[0] <= rect[0] < rect[2] <= work[2])
            self.assertTrue(work[1] <= rect[1] < rect[3] <= work[3])
            placement = dict(cacheGeneration=1, maximized=False, left=rect[0],
                             top=rect[1]-40, right=rect[2], bottom=rect[3]-40)
            self.assertTrue(frame.placement_matches(placement, rect, monitor, work))
            self.assertFalse(frame.placement_matches(placement, rect, work, work))
        with self.assertRaises(RuntimeError):
            frame.target_rect((0, 0, 820, 560), (0, 0, 820, 560), 96)

    def test_empty_capture_is_not_a_pass(self):
        import frame
        from PIL import Image
        sample = Image.new("RGB", (64, 64))
        self.assertFalse(frame.summary(sample)["captured"])
        sample.putdata([(i, 16, 32) for i in range(256)] * 16)
        self.assertTrue(frame.summary(sample)["captured"])

    def test_profile(self):
        cfg = dict(playerName="ExamplePlayer", clientRelativePath=play.PACK,
                   addedPackRelativePaths=[play.PACK], maxMemoryGb=4)
        play.profile(cfg)
        for field, value in (("playerName", "Other"), ("clientRelativePath", "Other"),
                             ("addedPackRelativePaths", []), ("maxMemoryGb", 8), ("skinPath", "other")):
            with self.subTest(field=field), self.assertRaises(RuntimeError):
                play.profile({**cfg, field: value})

    def test_timing(self):
        class Running:
            def check(self):
                pass

        actor = Running()
        with patch.object(play, "clock", return_value=1_300_000_000):
            for ms in (30_000, 30_001, 60_000, -1):
                with self.subTest(ms=ms), patch.object(play, "recorded", return_value=ms):
                    if ms == 30_000:
                        self.assertEqual(play.checkpoint(actor, actor, 1_000_000_000, 0), ms)
                    else:
                        with self.assertRaises(RuntimeError):
                            play.checkpoint(actor, actor, 1_000_000_000, 0)

    def test_save(self):
        header = b"\x08\x00\x09LevelName\x00\x0cQuickPlay-QA\x04\x00\x04Time"
        value = (150).to_bytes(8, "big")
        self.assertEqual(play.saved_ticks(header + value), 150)
        for raw in (header + bytes(8), header + value[:7], header.replace(b"QA", b"XX") + value):
            with self.assertRaises(RuntimeError):
                play.saved_ticks(raw)

    def test_private_job(self):
        def run(group):
            exe = Path(sys.executable)
            args = ["-B", "-I", "-c", "import time; time.sleep(0.6)"]
            child = group.spawn(exe, play.HERE, *args)
            self.assertGreater(clock(), 0)
            self.assertEqual(group.attach(child.pid, exe).birth, child.birth)
            self.assertIsNone(child.window(play.MAIN))
            with self.assertRaises(RuntimeError):
                group.attach(child.pid, play.EXE)
            child.exit(6)
            play.wait(3, lambda: not group.pids(), "job membership")
            with self.assertRaises(RuntimeError):
                group.attach(child.pid, exe)
            # Model a timeout. Job close must release a still-running owned child.
            sleeper = group.spawn(exe, play.HERE, "-B", "-I", "-c", "import time; time.sleep(30)")
            return win32api.OpenProcess(win32con.SYNCHRONIZE, False, sleeper.pid)

        handle = Group().exercise(run)
        try:
            self.assertEqual(win32event.WaitForSingleObject(handle, 5000), win32event.WAIT_OBJECT_0)
        finally:
            handle.Close()


if __name__ == "__main__":
    unittest.main()
