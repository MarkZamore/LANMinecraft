"""Build the pack helper with JDK 25 and exercise it in isolated Java processes."""
from pathlib import Path
import subprocess
import sys
import zipfile


def build(work):
    work = work.resolve()
    classes = work / "classes"
    classes.mkdir(parents=True, exist_ok=True)
    subprocess.run(["javac", "--release", "8", "-g:none", "-d", classes,
                    Path(__file__).with_name("XaeroNotifications.java")], check=True)
    jar = work / "xaero-notifications.jar"
    name = "lanminecraft/pack/xaero/XaeroNotifications.class"
    with zipfile.ZipFile(jar, "w") as archive:
        archive.writestr(zipfile.ZipInfo("META-INF/MANIFEST.MF"),
                         b"Manifest-Version: 1.0\r\nPremain-Class: lanminecraft.pack.xaero.XaeroNotifications\r\n\r\n")
        archive.writestr(zipfile.ZipInfo(name), (classes / name).read_bytes())
    for i, (mode, path, key) in enumerate([
            ("minimap", "xaero/minimap/client.cfg", b"update_notifications = "),
            ("world-map", "xaero/world-map/client.cfg", b"update_notifications = "),
            ("legacy-minimap", "xaerominimap.txt", b"updateNotification:"),
            ("legacy-world-map", "xaeroworldmap.txt", b"updateNotification:"),
            ("world-map", "xaeroworldmap.txt", b"updateNotification:")]):
        for j, prefix in enumerate([None, "личное\r\n".encode(), b"\xef\xbb\xbf"]):
            if prefix is None and i == 4:
                continue
            cwd = work / f"test-{i}-{j}"
            config = cwd / "config" / path
            config.parent.mkdir(parents=True, exist_ok=True)
            if prefix is not None:
                config.write_bytes(prefix + key + b"true\r\nzoom:2")
            expected = key + b"false\n" if prefix is None else prefix + key + b"false\r\nzoom:2"
            for attempt in range(2):
                subprocess.run(["java", "-Xverify:all", f"-javaagent:{jar}={mode}", "-version"],
                               cwd=cwd, check=True, capture_output=True)
                if config.read_bytes() != expected or (attempt and stamp != config.stat().st_mtime_ns):
                    raise ValueError((mode, path, prefix))
                stamp = config.stat().st_mtime_ns
            if i == 4 and (cwd / "config/xaero").exists():
                raise ValueError("Migration shadowed")
    return jar


if __name__ == "__main__":
    print(build(Path(sys.argv[1])))
