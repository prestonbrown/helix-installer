#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
"""List the assets to delete from a draft GitHub release so it carries only the installers.

usage: gh api --paginate repos/OWNER/REPO/releases --jq '.[]' | release_assets.py <tag>

Reads one release object per line on stdin and prints "<asset id> <asset name>" for every
asset of a DRAFT release tagged <tag> that is not an installer people download. A published
release is never touched. The updater bundles and their .sig files reach the updater through
workflow artifacts (scripts/updater_manifest.py), not through the release page.
"""
import json
import sys

# What a person downloads from the release page, one per platform package format.
DOWNLOAD_SUFFIXES = (".dmg", "-setup.exe", ".msi", ".deb", ".rpm", ".AppImage")


def is_download(name: str) -> bool:
    return name.endswith(DOWNLOAD_SUFFIXES)


def assets_to_delete(releases, tag):
    out = []
    for release in releases:
        if release.get("tag_name") != tag or not release.get("draft"):
            continue
        for asset in release.get("assets") or []:
            if not is_download(asset["name"]):
                out.append((asset["id"], asset["name"]))
    return out


def main(argv):
    if len(argv) != 2:
        print(__doc__.strip(), file=sys.stderr)
        return 2
    releases = [json.loads(line) for line in sys.stdin if line.strip()]
    for asset_id, name in assets_to_delete(releases, argv[1]):
        print(asset_id, name)
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
