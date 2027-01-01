"""Offline regressions for the live catalog reader."""
import hashlib
import io
import json
import unittest
import zipfile
from unittest.mock import patch

if __package__:
    from . import audit_catalog_cards as audit
else:
    import audit_catalog_cards as audit


class CatalogAuditTests(unittest.TestCase):
    def test_launcher_feature_contract(self):
        known = "preserve-steam-world-settings-v1"
        audit.validate_schema({"schemaVersion": 1})
        audit.validate_schema({"schemaVersion": 2, "requiredLauncherFeatures": [known]})
        for version, features in [(1, [known]), (1, None), (1, []), (2, None),
                                  (2, []), (2, [known, known]), (2, ["unknown"]),
                                  (2, [True]), (2, known), (3, [known])]:
            with self.subTest(version=version, features=features), self.assertRaises(ValueError):
                audit.validate_schema({"schemaVersion": version, "requiredLauncherFeatures": features})

    def setUp(self):
        self.entry = dict(id="example", relativePath="Pack",
                          source=dict(owner="owner", repo="repo", tag="pack-latest"))
        self.key = audit.source_key(self.entry)
        self.card = dict(schemaVersion=1, id="example", relativePath="Pack", name="Pack",
                         revision="a"*40, minecraftVersion="1.20.1", loader="forge",
                         mods=[dict(id="example", name="Example", version="1")])

    def inspect(self, stale_hash=False, old_zip=False, old_id=False):
        stream = io.BytesIO()
        with zipfile.ZipFile(stream, "w") as z:
            z.writestr("library.json", json.dumps(self.card))
            z.writestr("preview.jpg", b"\xff\xd8")
        blob = stream.getvalue()
        digest = hashlib.sha256(blob).hexdigest()
        library = dict(name=f"library-{digest}.zip", sha256=digest, sizeBytes=len(blob), revision="a"*40)
        manifest = json.dumps(dict(schemaVersion=1, revision="a"*40, library=library, modCount=1,
                                   minecraftVersion="1.20.1", loader=dict(type="forge"), files=[])).encode()
        inventory = dict(sourceJars={}, mods=[dict(id="old" if old_id else "example", version="1")])
        with patch.object(audit, "download", side_effect=[manifest, b"old" if old_zip else blob]), \
                patch.object(audit, "api", side_effect=[[dict(name="loaded-mods.json")], inventory]):
            return audit.inspect(self.entry, {self.key: "0"*64 if stale_hash else hashlib.sha256(manifest).hexdigest()})

    def test_stale_manifest_archive_or_same_count_replacement(self):
        self.assertIn("1 loaded IDs", self.inspect())
        with self.assertRaisesRegex(ValueError, "previewHashes"):
            self.inspect(stale_hash=True)
        with self.assertRaisesRegex(ValueError, "SHA256"):
            self.inspect(old_zip=True)
        with self.assertRaisesRegex(ValueError, "IDs or versions"):
            self.inspect(old_id=True)
        self.card["revision"] = "b"*40
        with self.assertRaisesRegex(ValueError, "revision"):
            self.inspect()

    def test_reviewed_inventory(self):
        if __package__:
            from .pack_library import apply_presentation
        else:
            from pack_library import apply_presentation
        self.card["mods"] += [dict(id="api", name="API"), dict(id="base", name="Base")]
        self.card["mods"][0]["parentId"] = "api"
        policy = dict(hiddenIds=["base"], libraryIds=["api"],
                      reviewedIdsSha256=hashlib.sha256(b"api\nbase\nexample").hexdigest())
        apply_presentation(self.card, policy)
        audit.check_presentation(self.card, policy)
        apply_presentation(self.card, policy)
        self.assertEqual(["example"], [x["id"] for x in self.card["mods"] if not x["isLibrary"]])
        self.assertIsNone(self.card["mods"][1]["parentId"])
        self.assertEqual(["base"], [x["id"] for x in self.card["technicalMods"]])
        with self.assertRaises(ValueError):
            audit.check_presentation(self.card, dict(policy, hiddenIds=[]))
        for overrides in [dict(hiddenIds=["api"]), dict(hiddenIds=["absent"]), dict(parents={"example": "example"})]:
            with self.assertRaises(ValueError):
                apply_presentation(self.card, dict(policy, **overrides))
        self.card["mods"].append(dict(id="new", name="New"))
        with self.assertRaisesRegex(ValueError, "Changed inventory"):
            apply_presentation(self.card, policy)

    def test_invalid_mod_tree(self):
        self.card["mods"][0]["parentId"] = "example"
        with self.assertRaisesRegex(ValueError, "cycle"):
            self.inspect()
        self.card["mods"].append(self.card["mods"][0])
        with self.assertRaisesRegex(ValueError, "Duplicate"):
            self.inspect()


if __name__ == "__main__":
    unittest.main()
