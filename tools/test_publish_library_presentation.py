import copy
import io
import json
from pathlib import Path
import unittest
from unittest.mock import patch
import zipfile

if __package__:
    from . import publish_library_presentation as batch
else:
    import publish_library_presentation as batch


def library(card):
    stream = io.BytesIO()
    with zipfile.ZipFile(stream, "w") as archive:
        archive.writestr("library.json", json.dumps(card))
        archive.writestr("preview.jpg", b"\xff\xd8\xff\xd9")
    data = stream.getvalue()
    digest = batch.sha(data)
    return data, dict(sha256=digest, sizeBytes=len(data), revision=card["revision"],
                      name=f"library-{digest}.zip")


class PublicationTests(unittest.TestCase):
    def setUp(self):
        self.folder = Path("Pack")
        self.entry = dict(source=dict(owner="MarkZamore", repo="Real", tag="pack-latest"),
                          id="stable", relativePath="Pack")
        self.catalog = dict(schemaVersion=1, packs=[self.entry], previewHashes={})
        rows = [dict(id=x, version="1", name=x, isLoadedMod=True, isLibrary=False)
                for x in ("first", "second")]
        card = dict(schemaVersion=1, id="stable", name="Pack", relativePath="Pack",
                    minecraftVersion="1.21", loader="Fabric", revision="a"*40, mods=rows)
        data, descriptor = library(card)
        self.old = dict(schemaVersion=1, library=descriptor, revision=card["revision"],
                        minecraftVersion="1.21", loader=dict(type="Fabric"), files=[])
        self.files = {self.folder / "manifest.json": json.dumps(self.old).encode(),
                      self.folder / "library.zip": data}
        self.card = dict(card, revision="b"*40, mods=rows[:1], technicalMods=rows[1:])
        self.stage()
        self.mock(Path, "read_bytes", autospec=True, side_effect=self.files.__getitem__)
        self.mock(batch.time, "sleep")

    def stage(self, **changes):
        data, descriptor = library(self.card)
        raw = json.dumps(dict(self.old, library=descriptor, revision=self.card["revision"], **changes))
        self.files[self.folder / "out/pack-manifest.json"] = raw.encode()
        self.files[self.folder / "out/assets" / descriptor["name"]] = data

    def mock(self, obj, attr, **kwargs):
        handle = patch.object(obj, attr, **kwargs)
        self.addCleanup(handle.stop)
        return handle.start()

    def prepare(self):
        return batch.prepare(self.folder, self.catalog)

    def test_inventory(self):
        item = self.prepare()
        self.assertEqual(item.repo, "Real")
        self.assertEqual(item.previous, batch.sha(self.files[self.folder / "manifest.json"]))
        self.card["technicalMods"][0]["version"] = "2"
        self.stage()
        with self.assertRaises(ValueError):
            self.prepare()

    def test_extra_manifest_edit_and_corrupt_zip(self):
        item = self.prepare()
        self.files[item.archive] += b"x"
        with self.assertRaises(ValueError):
            self.prepare()
        self.stage(files=[{}])
        with self.assertRaises(ValueError):
            self.prepare()

    def test_conflict_or_resume(self):
        item = self.prepare()
        old = dict(id=1, digest="sha256:" + item.previous)
        candidate = batch.sha(item.raw)
        stage = dict(id=2, digest="sha256:" + candidate, size=len(item.raw))
        backup = "previous-" + item.previous + ".json"
        rows = {"pack-manifest.json": dict(id=3, digest="sha256:" + "f"*64)}
        self.mock(batch.single, "assets", side_effect=lambda _: copy.deepcopy(rows))
        self.mock(batch.cards, "download", return_value=self.files[item.archive])
        run = self.mock(batch.single, "run")
        with self.assertRaises(ValueError):
            batch.check(item)
        run.assert_not_called()
        rows = {backup: old, "candidate-" + candidate + ".json": stage}
        batch.single.switch(item.repo, item.raw, item.previous, item.entry)
        self.assertEqual(run.call_args.args[-1], "name=pack-manifest.json")
        rows = {backup: old, "pack-manifest.json": stage}
        batch.single.switch(item.repo, item.raw, item.previous, item.entry)
        self.assertEqual(run.call_count, 1)
        batch.single.cleanup(item.repo, item.previous, candidate)
        self.assertEqual(run.call_args.args[-2], "DELETE")

    def test_published_policy_before_upload(self):
        item = self.prepare()
        rows = {"pack-manifest.json": dict(id=1, digest="sha256:" + item.previous)}
        self.mock(batch.single, "assets", return_value=rows)
        policy = dict(hiddenIds=[], libraryIds=[], reviewedIdsSha256=batch.sha(b"first\nsecond"))
        api = self.mock(batch.cards, "api", return_value=policy)
        run = self.mock(batch.previews, "run")
        batch.check(item)
        api.assert_not_called()
        with self.assertRaises(ValueError):
            batch.check(item, upload=True)
        run.assert_not_called()
        policy["hiddenIds"] = ["second"]
        data = self.files[item.archive]
        rows[item.archive.name] = dict(digest="sha256:" + batch.sha(data), size=len(data))
        batch.check(item, upload=True)
        run.assert_not_called()
        self.assertTrue(api.call_args.args[0].endswith("?ref=" + self.card["revision"]))

    def test_lost_backup_rename_response_restores_original(self):
        item = self.prepare()
        live = "pack-manifest.json"
        candidate = batch.sha(item.raw)
        rows = {live: dict(id=1, digest="sha256:" + item.previous),
                f"candidate-{candidate}.json": dict(id=2, digest="sha256:" + candidate, size=len(item.raw))}
        self.mock(batch.single, "assets", side_effect=lambda _: copy.deepcopy(rows))
        self.mock(batch.cards, "download", return_value=self.files[item.archive])

        def rename(*args):
            name = args[-1].removeprefix("name=")
            before, = [key for key, row in rows.items() if row["id"] == 1]
            rows[name] = rows.pop(before)
            if name != live:
                raise TimeoutError()

        self.mock(batch.single, "run", side_effect=rename)
        with self.assertRaises(TimeoutError):
            batch.single.switch(item.repo, item.raw, item.previous, item.entry)
        self.assertEqual(rows[live]["id"], 1)

    def test_partial_batch_reconciles_without_cleanup(self):
        item = self.prepare()
        self.mock(batch, "check")
        self.mock(batch.single, "switch", side_effect=TimeoutError())
        sync = self.mock(batch.previews, "synchronize")
        cleanup = self.mock(batch.single, "cleanup")
        with self.assertRaises(RuntimeError):
            batch.apply([item], True)
        sync.assert_called_once_with(True)
        cleanup.assert_not_called()

    def test_verification_precedes_cleanup_and_single_sync(self):
        item = self.prepare()
        other = copy.deepcopy(item)
        other.entry["source"]["repo"] = "Other"
        self.catalog["packs"].append(other.entry)
        items = [item, other]
        pins = {r.key: batch.sha(r.raw) for r in items}
        self.catalog["previewHashes"] = pins
        self.mock(batch, "check")
        switch = self.mock(batch.single, "switch")
        cleanup = self.mock(batch.single, "cleanup")
        sync = self.mock(batch.previews, "synchronize")
        self.mock(batch.previews, "snapshot", return_value=("rev", self.catalog))
        inspect = self.mock(batch.cards, "inspect", side_effect=TimeoutError())
        batch.apply(items, False)
        switch.assert_not_called()
        sync.assert_not_called()
        with self.assertRaises(RuntimeError):
            batch.apply(items, True)
        sync.assert_called_once_with(True, pins=pins)
        cleanup.assert_not_called()
        inspect.side_effect = None
        batch.apply(items, True)
        self.assertEqual(cleanup.call_count, 2)
        self.assertEqual(sync.call_count, 2)

    def test_group_rejects_one_superseded_pin(self):
        item = self.prepare()
        self.mock(batch.previews, "lookup", return_value=(item.key, "a"*64))
        with self.assertRaises(ValueError):
            batch.previews.refresh(self.catalog, pins={item.key: "b"*64})
        self.assertFalse(self.catalog["previewHashes"])


if __name__ == "__main__":
    unittest.main()
