#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
"""Tests for updater_manifest.py, on bundles named the way the Tauri bundler names them."""
import base64
import json
import shutil
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import updater_manifest  # noqa: E402

BASE = "https://releases.helixscreen.org/installer/app"


# As download-artifact leaves the release's update bundles: one folder per workflow artifact.
RELEASE = [
    "updater-windows/HelixScreen Installer_0.1.0_x64-setup.exe",
    "updater-linux/HelixScreen Installer_0.1.0_amd64.AppImage",
    "updater-linux-arm64/HelixScreen Installer_0.1.0_aarch64.AppImage",
    "updater-macos/HelixScreen Installer.app.tar.gz",
]


def signature(name, version):
    file = name.replace("\n", " ")
    comment = f"trusted comment: timestamp:0\tfile:{file}\tversion:{version}"
    return base64.b64encode(f"untrusted comment: x\nsig\n{comment}\nsig\n".encode()).decode()


def bundles(root: Path, names, version):
    for rel in names:
        p = root / rel
        p.parent.mkdir(parents=True, exist_ok=True)
        p.write_bytes(b"bundle " + rel.encode())
        Path(str(p) + ".sig").write_text(signature(p.name, version) + "\n")


class UpdaterManifest(unittest.TestCase):
    def build(self, names, version="0.1.0", signed_version=None):
        d = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, d)
        bundles(d / "in", names, signed_version or version)
        manifest = updater_manifest.build(d / "in", BASE, d / "out", version)
        return manifest, d / "out"

    def refusal(self, *args, **kwargs):
        with self.assertRaises(SystemExit) as refused:
            self.build(*args, **kwargs)
        return str(refused.exception)

    def test_each_platform_gets_its_own_bundle_under_a_versioned_name(self):
        manifest, out = self.build(RELEASE)
        self.assertEqual(manifest["version"], "0.1.0")
        name = "HelixScreen_Installer_0.1.0"
        mac = f"{name}.app.tar.gz"
        expected = {
            "windows-x86_64": f"{name}_x64-setup.exe",
            "linux-x86_64": f"{name}_amd64.AppImage",
            "linux-aarch64": f"{name}_aarch64.AppImage",
            "darwin-x86_64": mac,
            "darwin-aarch64": mac,
        }
        urls = {key: p["url"] for key, p in manifest["platforms"].items()}
        self.assertEqual(urls, {k: f"{BASE}/0.1.0/{n}" for k, n in expected.items()})
        for file in expected.values():
            self.assertTrue((out / file).is_file(), file)
            self.assertTrue((out / f"{file}.sig").is_file(), file)
        self.assertEqual(
            manifest["platforms"]["darwin-aarch64"]["signature"],
            signature("HelixScreen Installer.app.tar.gz", "0.1.0"),
        )
        self.assertEqual(json.loads((out / "latest.json").read_text()), manifest)
        # Both Mac architectures share one file, so it is signed once.
        self.assertEqual(
            updater_manifest.signing_list(manifest, out),
            [
                f"0.1.0 windows-x86_64 nsis {out}/{name}_x64-setup.exe",
                f"0.1.0 linux-x86_64 appimage {out}/{name}_amd64.AppImage",
                f"0.1.0 linux-aarch64 appimage {out}/{name}_aarch64.AppImage",
                f"0.1.0 darwin-universal app {out}/{mac}",
            ],
        )

    def test_a_release_without_every_platform_is_refused_and_names_the_missing_one(self):
        for left_out, key in zip(
            RELEASE, ["windows-x86_64", "linux-x86_64", "linux-aarch64", "darwin-x86_64"]
        ):
            self.assertIn(key, self.refusal([n for n in RELEASE if n != left_out]))

    def test_a_bundle_without_its_signature_file_counts_as_missing(self):
        d = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, d)
        bundles(d / "in", RELEASE, "0.1.0")
        Path(str(d / "in" / RELEASE[1]) + ".sig").unlink()
        with self.assertRaisesRegex(SystemExit, "linux-x86_64"):
            updater_manifest.build(d / "in", BASE, d / "out", "0.1.0")

    def test_a_bundle_of_another_version_is_refused(self):
        old = "updater-windows/HelixScreen Installer_0.0.9_x64-setup.exe"
        self.assertIn("0.0.9", self.refusal([old, *RELEASE[1:]]))
        self.assertIn("does not say", self.refusal(RELEASE, signed_version="0.0.9"))

    def test_a_bundle_whose_name_cannot_go_in_the_signing_list_is_refused(self):
        odd = "updater-linux/HelixScreen\nInstaller_0.1.0_amd64.AppImage"
        self.assertIn("not a name", self.refusal([RELEASE[0], odd, *RELEASE[2:]]))


if __name__ == "__main__":
    unittest.main()
