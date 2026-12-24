#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
"""Build the Tauri updater manifest (latest.json) from the release bundles.

usage: updater_manifest.py <bundles-dir> <base-url> <out-dir> <version>

All five platforms must be there: a copy whose platform is left out never hears of the update.
Every updater bundle found under <bundles-dir> (with its .sig) is copied flat into <out-dir>
under its published name, and <out-dir>/latest.json points each platform at
<base-url>/<version>/<published name>. <version> is the app's (crates/app/tauri.conf.json):
the bundler leaves it out of the macOS tarball's name.

Prints "<version> <target> <kind> <path in out-dir>" for each bundle copied: what
scripts/sign-printer-list.sh --app-bundles signs it as.
"""
import base64
import json
import re
import shutil
import sys
from datetime import datetime, timezone
from pathlib import Path
from urllib.parse import quote

# platform key -> (suffix the updater bundle ends with, extra requirement on its name, the target
# and kind the app expects it signed as: AppBundle in crates/core/src/app_update.rs)
PLATFORMS = {
    "windows-x86_64": ("-setup.exe", None, "windows-x86_64", "nsis"),
    "linux-x86_64": (".AppImage", "x86_64|amd64", "linux-x86_64", "appimage"),
    "linux-aarch64": (".AppImage", "aarch64|arm64", "linux-aarch64", "appimage"),
    "darwin-x86_64": (".app.tar.gz", None, "darwin-universal", "app"),
    "darwin-aarch64": (".app.tar.gz", None, "darwin-universal", "app"),
}


def find_bundle(files, suffix, name_re):
    hits = [
        f
        for f in files
        if f.name.endswith(suffix)
        and Path(str(f) + ".sig") in files
        and (name_re is None or re.search(name_re, f.name))
    ]
    if len(hits) > 1:
        raise SystemExit(f"more than one {suffix} bundle: {[h.name for h in hits]}")
    return hits[0] if hits else None


def signed_fields(sig: str):
    """The tab-separated fields of the trusted comment in `sig`, a signature the Tauri CLI wrote.
    The app refuses an update whose comment does not name its version."""
    try:
        lines = base64.b64decode(sig, validate=True).decode().splitlines()
        return lines[2].removeprefix("trusted comment: ").split("\t")
    except (ValueError, IndexError):
        return []


def published_name(bundle: Path, suffix: str, version: str) -> str:
    """The bundle's name in the bucket: no spaces, and always carrying the version, so one
    release's files never overwrite another's in a cache."""
    stem = bundle.name[: -len(suffix)].replace(" ", "_")
    if version not in stem:
        stem = f"{stem}_{version}"
    name = stem + suffix
    if not re.fullmatch(r"[A-Za-z0-9._-]+", name):
        raise SystemExit(f"{bundle.name!r} is not a name to publish")
    return name


def signing_list(manifest, out: Path):
    """One "<version> <target> <kind> <path>" line for each bundle `manifest` offers."""
    lines = []
    for key, platform in manifest["platforms"].items():
        _, _, target, kind = PLATFORMS[key]
        name = platform["url"].rsplit("/", 1)[1]
        line = f"{manifest['version']} {target} {kind} {out / name}"
        if line not in lines:
            lines.append(line)
    return lines


def build(bundles: Path, base_url: str, out: Path, version: str):
    files = {p for p in bundles.rglob("*") if p.is_file()}
    platforms = {}
    for key, (suffix, name_re, _, _) in PLATFORMS.items():
        bundle = find_bundle(files, suffix, name_re)
        if bundle is None:
            raise SystemExit(f"no signed update bundle for {key}")
        m = re.search(r"_(\d+\.\d+\.\d+[^_]*?)_", bundle.name)
        if m is not None and m.group(1) != version:
            raise SystemExit(f"{bundle.name} is not version {version}")
        sig = Path(str(bundle) + ".sig").read_text().strip()
        if f"version:{version}" not in signed_fields(sig):
            raise SystemExit(f"{bundle.name}.sig does not say it signs version {version}")
        platforms[key] = (bundle, published_name(bundle, suffix, version), sig)
    out.mkdir(parents=True, exist_ok=True)
    manifest = {
        "version": version,
        "pub_date": datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
        "platforms": {},
    }
    for key, (bundle, name, sig) in platforms.items():
        shutil.copy(bundle, out / name)
        shutil.copy(str(bundle) + ".sig", out / (name + ".sig"))
        manifest["platforms"][key] = {
            "signature": sig,
            "url": f"{base_url.rstrip('/')}/{version}/{quote(name)}",
        }
    (out / "latest.json").write_text(json.dumps(manifest, indent=2) + "\n")
    return manifest


if __name__ == "__main__":
    if len(sys.argv) != 5:
        raise SystemExit(__doc__)
    out_dir = Path(sys.argv[3])
    built = build(Path(sys.argv[1]), sys.argv[2], out_dir, sys.argv[4])
    print("\n".join(signing_list(built, out_dir)))
