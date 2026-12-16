#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
"""Tests for release_assets.py, on asset names the Tauri bundler and tauri-action produce."""
import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import release_assets  # noqa: E402

DOWNLOADS = [
    "HelixScreen.Installer_0.2.0_universal.dmg",
    "HelixScreen.Installer_0.2.0_x64-setup.exe",
    "HelixScreen.Installer_0.2.0_x64_en-US.msi",
    "HelixScreen.Installer_0.2.0_amd64.deb",
    "HelixScreen.Installer_0.2.0_arm64.deb",
    "HelixScreen.Installer-0.2.0-1.x86_64.rpm",
    "HelixScreen.Installer_0.2.0_amd64.AppImage",
    "HelixScreen.Installer_0.2.0_aarch64.AppImage",
]
UPDATER_ONLY = [
    "HelixScreen.Installer_universal.app.tar.gz",
    "HelixScreen.Installer_universal.app.tar.gz.sig",
    "HelixScreen.Installer_0.2.0_x64-setup.exe.sig",
    "HelixScreen.Installer_0.2.0_x64_en-US.msi.sig",
    "HelixScreen.Installer_0.2.0_amd64.AppImage.sig",
    "HelixScreen.Installer_0.2.0_amd64.deb.sig",
]


def release(tag, names, draft=True):
    return {
        "tag_name": tag,
        "draft": draft,
        "assets": [{"id": 100 + i, "name": n} for i, n in enumerate(names)],
    }


class ReleaseAssets(unittest.TestCase):
    def deleted(self, releases, tag="v0.2.0"):
        return sorted(name for _, name in release_assets.assets_to_delete(releases, tag))

    def test_only_the_updater_files_are_deleted_from_the_draft(self):
        self.assertEqual(self.deleted([release("v0.2.0", DOWNLOADS + UPDATER_ONLY)]),
                         sorted(UPDATER_ONLY))

    def test_every_installer_stays(self):
        for name in DOWNLOADS:
            with self.subTest(name=name):
                self.assertTrue(release_assets.is_download(name))

    def test_a_published_release_is_never_touched(self):
        self.assertEqual(self.deleted([release("v0.2.0", UPDATER_ONLY, draft=False)]), [])

    def test_another_tags_draft_is_never_touched(self):
        self.assertEqual(self.deleted([release("v0.1.9", UPDATER_ONLY)]), [])

    def test_ids_are_the_assets_own(self):
        rel = release("v0.2.0", ["a.dmg", "a.app.tar.gz"])
        self.assertEqual(release_assets.assets_to_delete([rel], "v0.2.0"), [(101, "a.app.tar.gz")])


if __name__ == "__main__":
    unittest.main()
