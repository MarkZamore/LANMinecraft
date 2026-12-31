"""Synthetic, offline checks for the cache boundary. No real Cargo home is used."""
from datetime import datetime, timedelta, timezone
import errno
import hashlib
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

import dependencies as cache


class CacheTest(unittest.TestCase):
    def setUp(self):
        runs = Path(__file__).resolve().parents[3] / "artifacts/agent-runs"
        runs.mkdir(parents=True, exist_ok=True)
        tmp = tempfile.TemporaryDirectory(prefix="ci-registry-", dir=runs)
        self.addCleanup(tmp.cleanup)
        self.root = root = Path(tmp.name)
        now = datetime.now(timezone.utc)
        (root / "RUN.json").write_text(json.dumps(dict(
            owner="test_dependencies", purpose="synthetic Cargo cache", expectedSizeGiB=0.001,
            createdAt=now.isoformat(), deleteBy=(now + timedelta(hours=1)).isoformat(),
            requiredResults=["unittest result"])))
        self.home, self.stage, self.target = root / "home", root / "stage", root / "target"
        self.target.mkdir()
        self.archive = self.home / cache.SPARSE / "md-5-0.10.6.crate"
        self.archive.parent.mkdir(parents=True)
        self.archive.write_bytes(b"pinned")
        self.pin = dict(name="md-5", version="0.10.6", source=cache.CRATES_IO,
                        checksum=hashlib.sha256(b"pinned").hexdigest())
        (root / "Cargo.lock").write_text("[[package]]\n" + "".join(
            f'{key} = "{value}"\n' for key, value in self.pin.items()))
        metadata = {"packages": [{"targets": [{"name": "LANMinecraft"}, {"name": "lm_io"}]}]}
        mock = patch.object(cache.subprocess, "check_output", return_value=json.dumps(metadata))
        mock.start()
        self.addCleanup(mock.stop)

    def save(self):
        cache.copy_filtered(self.target, self.stage, "debug", self.root, self.home, False)

    def restore(self):
        cache.copy_filtered(self.stage, self.root / "new", "debug", self.root, self.root / "fresh", True)

    def test_only_pinned_dependency_files_roundtrip(self):
        (self.home / "credentials.toml").write_bytes(b"private")
        self.archive.with_name("unrelated-1.0.0.crate").write_bytes(b"other")
        keep = ["debug/deps/libmd5-1234123412341234.rlib",
                "debug/.fingerprint/md-5-1234123412341234/lib-md5",
                f"{cache.TARGET}/debug/build/md-5-1234123412341234/output"]
        skip = ["debug/deps/liblm_io-1234123412341234.rlib", "debug/LANMinecraft.exe",
                "debug/deps/md5-1234123412341234.exe", "release/deps/libmd5-1234123412341234.rlib"]
        for item in keep + skip:
            path = self.target / item
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(b"sample")
        self.save()
        self.assertTrue(all((self.target / item).exists() for item in keep + skip))
        files = {p.relative_to(self.stage).as_posix() for p in self.stage.rglob("*") if p.is_file()}
        self.assertEqual(files, set(keep + ["crates/" + self.archive.name]))
        self.restore()
        for item in keep:
            self.assertEqual((self.root / "new" / item).read_bytes(), b"sample")
            self.assertFalse((self.stage / item).exists())
        self.assertEqual((self.root / "fresh" / cache.SPARSE / self.archive.name).read_bytes(), b"pinned")

    def test_unsafe_names_and_bad_checksums(self):
        for bad in [{"name": "../other"}, {"version": "1.2.3:stream"}, {"checksum": "bad"}]:
            with self.assertRaises(ValueError):
                list(cache.archives([self.pin | bad]))
        self.archive.write_bytes(b"corrupt")
        with self.assertRaisesRegex(ValueError, "checksum"):
            self.save()
        self.archive.write_bytes(b"pinned")
        self.save()
        (self.stage / "crates" / self.archive.name).write_bytes(b"tampered")
        with self.assertRaisesRegex(ValueError, "checksum"):
            self.restore()
        self.assertFalse((self.root / "fresh").exists())

    def test_cross_volume_and_no_overwrite(self):
        item = Path("debug/deps/libmd5-1234123412341234.rlib")
        path = self.target / item
        path.parent.mkdir(parents=True)
        path.write_bytes(b"sample")
        with patch.object(cache.os, "link", side_effect=OSError(errno.EXDEV, "cross-volume")):
            self.save()
        existing = self.root / "fresh" / cache.SPARSE / self.archive.name
        existing.parent.mkdir(parents=True)
        existing.write_bytes(b"existing")
        with patch.object(Path, "rename", side_effect=OSError(errno.EXDEV, "cross-volume")):
            self.restore()
        self.assertEqual(existing.read_bytes(), b"existing")
        self.assertEqual((self.root / "new" / item).read_bytes(), b"sample")
        with self.assertRaisesRegex(ValueError, "not empty"):
            self.restore()


if __name__ == "__main__":
    unittest.main()
