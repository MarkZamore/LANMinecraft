import copy
import subprocess
import unittest
from unittest.mock import patch

if __package__:
    from . import catalog_previews as preview
else:
    import catalog_previews as preview


class CatalogTests(unittest.TestCase):
    def setUp(self):
        self.source = dict(owner="MarkZamore", repo="Pack", tag="pack-latest")
        self.key = preview.target("Pack")
        self.catalog = dict(schemaVersion=1, packs=[dict(source=self.source, id="one")],
                            previewHashes={self.key: "a"*64}, other=1)
        self.writes = 0
        def write(sha, document):
            self.assertEqual(sha, "old")
            self.catalog = copy.deepcopy(document)
            self.writes += 1
        for name, action in [
            ("snapshot", lambda: ("old", copy.deepcopy(self.catalog))),
            ("lookup", lambda src: (self.key, "b"*64)),
            ("verify_card", lambda catalog, key: None), ("write", write)
        ]:
            mock = patch.object(preview, name, side_effect=action)
            mock.start()
            self.addCleanup(mock.stop)
        delay = patch.object(preview.time, "sleep")
        delay.start()
        self.addCleanup(delay.stop)

    def test_stale_then_idempotent(self):
        with self.assertRaises(ValueError):
            preview.synchronize(attempts=1)
        preview.synchronize(True, self.key, "b"*64)
        preview.synchronize(True)
        self.assertEqual(self.writes, 1)
        self.assertEqual(self.catalog["previewHashes"][self.key], "b"*64)

    def test_concurrent_edit(self):
        store = preview.write.side_effect
        def race(sha, doc):
            if self.catalog["other"] == 1:
                self.catalog["other"] = 2
                raise subprocess.CalledProcessError(1, "PUT")
            store(sha, doc)
        preview.write.side_effect = race
        preview.synchronize(True)
        self.assertEqual(self.catalog["other"], 2)
        self.assertEqual(self.writes, 1)

    def test_lost_response(self):
        store = preview.write.side_effect
        def lost(*args):
            store(*args)
            raise TimeoutError()
        preview.write.side_effect = lost
        preview.synchronize(True)
        self.assertEqual(self.writes, 1)

    def test_superseded_after_write(self):
        preview.lookup.side_effect = [(self.key, h*64) for h in "bcc"]
        with self.assertRaises(ValueError):
            preview.synchronize(True, self.key, "b"*64, attempts=2)

    def test_missing_source(self):
        with self.assertRaises(ValueError):
            preview.synchronize(True, preview.target("Other"), attempts=1)
        preview.write.assert_not_called()

    def test_ci_rejects_old_cache(self):
        with self.assertRaises(SystemExit):
            preview.wait_preview(self.key, 0)
        preview.synchronize(True)
        preview.wait_preview(self.key, 0)

    def test_network_failure(self):
        preview.lookup.side_effect = TimeoutError()
        with self.assertRaises(TimeoutError):
            preview.synchronize(True, attempts=2)
        preview.write.assert_not_called()


if __name__ == "__main__":
    unittest.main()
