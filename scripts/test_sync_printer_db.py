#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
"""Tests for sync_printer_db.py: the installer's copy of HelixScreen's printer database."""
import datetime
import json
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import sync_printer_db as sp  # noqa: E402


def source_db():
    return {
        "version": "2.0",
        "description": "dropped",
        "printers": [
            {
                "id": "voron_v2",
                "name": "Voron 2.4",
                "manufacturer": "Voron",
                "image": "voron-v2.png",
                "preset": "dropped",
                "heuristics": [
                    {"type": "object_exists", "field": "printer_objects", "pattern": "quad_gantry_level",
                     "confidence": 90, "reason": "dropped"},
                ],
            },
            {
                "id": "k2",
                "name": "K2",
                "image": "k2.png",
                "image_variants": [{"when": {"filament_system": "cfs"}, "image": "k2-cfs.png"}],
                "show_in_list": False,
            },
        ],
    }


def at(text):
    return datetime.datetime.strptime(text, "%Y-%m-%d %H:%M:%S").replace(tzinfo=datetime.timezone.utc)


def shipped(db, now="2026-12-16 18:00:00"):
    return sp.render(sp.stamp(sp.strip(db), None, at(now)))


class Tree:
    """A HelixScreen checkout and an installer manifest folder in a temporary directory."""

    def __init__(self, tmp, db):
        self.root = Path(tmp)
        self.src = self.root / "helixscreen"
        (self.src / sp.SOURCE_DB).parent.mkdir(parents=True)
        (self.src / sp.SOURCE_IMG).mkdir(parents=True)
        (self.src / sp.SOURCE_DB).write_text(json.dumps(db))
        self.db = self.root / "printer_database.json"
        self.img = self.root / "img"
        self.img.mkdir()

    def picture(self, name, where=None):
        (where or self.img).joinpath(name).write_bytes(b"png")


class StripTest(unittest.TestCase):
    def test_keeps_identification_and_pictures_in_source_order(self):
        out = sp.strip(source_db())
        self.assertEqual(out["version"], "2.0")
        self.assertEqual([p["id"] for p in out["printers"]], ["voron_v2", "k2"])
        self.assertNotIn("preset", out["printers"][0])
        self.assertNotIn("description", out)
        self.assertEqual(out["printers"][0]["heuristics"][0]["confidence"], 90)
        self.assertNotIn("reason", out["printers"][0]["heuristics"][0])
        self.assertIs(out["printers"][1]["show_in_list"], False)

    def test_images_include_variants(self):
        self.assertEqual(sp.images(sp.strip(source_db())), ["voron-v2.png", "k2.png", "k2-cfs.png"])


class CheckTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.t = Tree(self.tmp.name, source_db())
        for n in ("voron-v2.png", "k2.png", "k2-cfs.png"):
            self.t.picture(n)
        self.t.db.write_text(shipped(source_db()))

    def tearDown(self):
        self.tmp.cleanup()

    def test_a_synced_copy_passes(self):
        self.assertEqual(sp.check(self.t.src, self.t.db, self.t.img), [])

    def test_a_copy_not_in_stripped_form_fails(self):
        self.t.db.write_text(json.dumps(source_db()))
        self.assertTrue(any("stripped" in f for f in sp.check(None, self.t.db, self.t.img)))

    def test_a_missing_picture_fails(self):
        (self.t.img / "k2-cfs.png").unlink()
        self.assertTrue(any("k2-cfs.png" in f for f in sp.check(None, self.t.db, self.t.img)))

    def test_an_empty_picture_fails(self):
        (self.t.img / "k2.png").write_bytes(b"")
        self.assertTrue(any("k2.png" in f for f in sp.check(None, self.t.db, self.t.img)))

    def test_a_picture_name_with_a_path_fails(self):
        db = source_db()
        db["printers"][0]["image"] = "../voron-v2.png"
        self.t.db.write_text(shipped(db))
        self.assertTrue(any("plain .png" in f for f in sp.check(None, self.t.db, self.t.img)))

    def test_another_major_version_fails(self):
        db = source_db()
        db["version"] = "3.0"
        self.t.db.write_text(shipped(db))
        self.assertTrue(any("3.0" in f for f in sp.check(None, self.t.db, self.t.img)))

    def test_a_copy_without_a_sync_stamp_fails(self):
        self.t.db.write_text(sp.render(sp.strip(source_db())))
        self.assertTrue(any("stamp" in f for f in sp.check(None, self.t.db, self.t.img)))

    def test_a_copy_behind_its_source_fails(self):
        db = source_db()
        db["printers"][0]["name"] = "Voron 2.4r2"
        (self.t.src / sp.SOURCE_DB).write_text(json.dumps(db))
        self.assertTrue(any("differs" in f for f in sp.check(self.t.src, self.t.db, self.t.img)))
        self.assertEqual(sp.check(None, self.t.db, self.t.img), [])


class SyncTest(unittest.TestCase):
    def test_sync_writes_the_copy_and_keeps_existing_pictures(self):
        with tempfile.TemporaryDirectory() as tmp:
            t = Tree(tmp, source_db())
            for n in ("voron-v2.png", "k2.png", "k2-cfs.png"):
                t.picture(n)
            sp.sync(t.src, t.db, t.img, now=at("2026-12-16 18:00:00"))
            self.assertEqual(
                json.loads(t.db.read_text()), {**sp.strip(source_db()), "version": "2.0.20261216180000"}
            )
            self.assertEqual((t.img / "k2.png").read_bytes(), b"png")

    def test_refreshing_renders_every_picture_again(self):
        with tempfile.TemporaryDirectory() as tmp:
            t = Tree(tmp, source_db())
            for n in ("voron-v2.png", "k2.png", "k2-cfs.png"):
                t.picture(n)
                t.picture(n, t.src / sp.SOURCE_IMG)
            rendered = []
            real = sp.make_image
            sp.make_image = lambda src, dest: rendered.append(dest.name)
            try:
                sp.sync(t.src, t.db, t.img)
                self.assertEqual(rendered, [])
                sp.sync(t.src, t.db, t.img, refresh_images=True)
            finally:
                sp.make_image = real
            self.assertEqual(sorted(rendered), ["k2-cfs.png", "k2.png", "voron-v2.png"])

    def test_the_stamp_moves_only_when_the_content_does_and_always_forward(self):
        with tempfile.TemporaryDirectory() as tmp:
            t = Tree(tmp, source_db())
            for n in ("voron-v2.png", "k2.png", "k2-cfs.png"):
                t.picture(n)
            version = lambda: json.loads(t.db.read_text())["version"]  # noqa: E731
            sp.sync(t.src, t.db, t.img, now=at("2026-12-16 18:00:00"))
            sp.sync(t.src, t.db, t.img, now=at("2026-12-20 09:00:00"))
            self.assertEqual(version(), "2.0.20261216180000")
            changed = source_db()
            changed["printers"][0]["name"] = "Voron 2.4r2"
            (t.src / sp.SOURCE_DB).write_text(json.dumps(changed))
            sp.sync(t.src, t.db, t.img, now=at("2026-12-20 09:00:00"))
            self.assertEqual(version(), "2.0.20261220090000")
            # A clock behind the last stamp still moves it forward.
            changed["printers"][0]["name"] = "Voron 2.4r3"
            (t.src / sp.SOURCE_DB).write_text(json.dumps(changed))
            sp.sync(t.src, t.db, t.img, now=at("2026-01-01 00:00:00"))
            self.assertEqual(version(), "2.0.20261220090001")
            self.assertEqual(sp.check(t.src, t.db, t.img), [])

    def test_sync_refuses_a_picture_the_source_lacks(self):
        with tempfile.TemporaryDirectory() as tmp:
            t = Tree(tmp, source_db())
            with self.assertRaises(sp.SyncError):
                sp.sync(t.src, t.db, t.img)


if __name__ == "__main__":
    unittest.main()
