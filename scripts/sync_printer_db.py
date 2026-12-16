#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
"""Copies HelixScreen's printer database into manifest/printer_database.json, with its pictures.

HelixScreen's assets/config/printer_database.json is the source of truth for telling printers apart.
The installer publishes a copy beside the printer list and bundles the same copy into the app, so it
names printers the way HelixScreen does. The copy keeps only what identification and pictures need:

  {"version": "<the database's>.<sync stamp>", "printers": [{id, name, manufacturer, image, image_variants,
   heuristics (without their reasons), show_in_list}, ...]}

Every picture the copy names is made at 240 px under manifest/img/printers/ from HelixScreen's
assets/images/printers/, unless it is already there (ImageMagick's `convert`).

  sync_printer_db.py --from <helixscreen checkout>          write the copy and any missing pictures
  sync_printer_db.py --from <...> --refresh-images          also render every existing picture again
  sync_printer_db.py --check                                exit 1 when the copy is not in the stripped
                                                            form, or names a picture that is missing
  sync_printer_db.py --check --from <helixscreen checkout>  also exit 1 when it differs from the source
"""
import argparse
import datetime
import json
import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
DB = ROOT / "manifest" / "printer_database.json"
IMG = ROOT / "manifest" / "img" / "printers"
SOURCE_DB = Path("assets/config/printer_database.json")
SOURCE_IMG = Path("assets/images/printers")
PRINTER_KEYS = ("id", "name", "manufacturer", "image", "image_variants", "heuristics", "show_in_list")
HEURISTIC_DROP = ("reason",)
IMAGE_NAME = re.compile(r"^[a-z0-9][a-z0-9._-]*\.png$")
SIZE = "240x240"
SUPPORTED_MAJOR = "2"
# The copy's version is the source's with a sync stamp after it ("2.0.20261216185300"): HelixScreen
# keeps its version at 2.0 across content changes, and the app tells a newer copy from an older one
# by comparing versions part by part.
STAMPED = re.compile(r"^(?P<base>.+)\.(?P<stamp>\d{14})$")


class SyncError(Exception):
    pass


def strip(db):
    """The copy the installer ships: identification and pictures only, in the source's order."""
    printers = []
    for p in db.get("printers", []):
        if not isinstance(p, dict):
            continue
        out = {k: p[k] for k in PRINTER_KEYS if k in p}
        if "heuristics" in out:
            out["heuristics"] = [
                {k: v for k, v in h.items() if k not in HEURISTIC_DROP} for h in out["heuristics"]
            ]
        printers.append(out)
    return {"version": db.get("version", ""), "printers": printers}


def unstamped(version):
    """The source's version, without the sync stamp."""
    m = STAMPED.match(version)
    return m["base"] if m else version


def stamp(copy, previous, now):
    """`copy` (a stripped source) with a stamped version: the previous copy's stamp when only the
    stamp would change, else a new one from `now` that is later than the previous stamp."""
    old = STAMPED.match(str((previous or {}).get("version", "")))
    if old and {**previous, "version": old["base"]} == copy:
        return {**copy, "version": previous["version"]}
    new = int(now.strftime("%Y%m%d%H%M%S"))
    if old:
        new = max(new, int(old["stamp"]) + 1)
    return {**copy, "version": f"{copy['version']}.{new:014d}"}


def render(db):
    return json.dumps(db, indent=1, ensure_ascii=False) + "\n"


def images(db):
    """Every picture the database names, in first-named order."""
    seen = []
    for p in db["printers"]:
        names = [p.get("image")] + [v.get("image") for v in p.get("image_variants", [])]
        for n in names:
            if n and n not in seen:
                seen.append(n)
    return seen


def problems(db, img_dir=IMG):
    """What is wrong with a stripped copy as the installer ships it."""
    found = []
    major = str(db.get("version", "")).split(".")[0]
    if major != SUPPORTED_MAJOR:
        found.append(f"version {db.get('version')!r} is not {SUPPORTED_MAJOR}.x")
    if not STAMPED.match(str(db.get("version", ""))):
        found.append(f"version {db.get('version')!r} has no sync stamp; run sync_printer_db.py --from")
    for name in images(db):
        if not IMAGE_NAME.match(name):
            found.append(f"picture name {name!r} is not a plain .png file name")
            continue
        p = img_dir / name
        if not p.is_file() or p.stat().st_size == 0:
            found.append(f"picture {name} is not under {img_dir}")
    return found


def make_image(src, dest):
    subprocess.run(
        ["convert", str(src), "-resize", SIZE, "-strip", f"PNG8:{dest}"],
        check=True,
    )


def sync(source_root, db_path=DB, img_dir=IMG, refresh_images=False, now=None):
    src = json.loads((source_root / SOURCE_DB).read_text())
    previous = json.loads(db_path.read_text()) if db_path.is_file() else None
    now = now or datetime.datetime.now(datetime.timezone.utc)
    db = stamp(strip(src), previous, now)
    for name in images(db):
        if not IMAGE_NAME.match(name):
            raise SyncError(f"picture name {name!r} is not a plain .png file name")
        dest = img_dir / name
        if dest.is_file() and dest.stat().st_size > 0 and not refresh_images:
            continue
        original = source_root / SOURCE_IMG / name
        if not original.is_file():
            raise SyncError(f"{name} is not under {source_root / SOURCE_IMG}")
        make_image(original, dest)
    db_path.write_text(render(db))
    left = problems(db, img_dir)
    if left:
        raise SyncError("; ".join(left))


def check(source_root, db_path=DB, img_dir=IMG):
    text = db_path.read_text()
    db = json.loads(text)
    found = []
    if render(strip(db)) != text:
        found.append(f"{db_path} is not in the stripped form; run sync_printer_db.py --from")
    found += problems(db, img_dir)
    if source_root is not None:
        src = json.loads((source_root / SOURCE_DB).read_text())
        if strip(src) != {**db, "version": unstamped(str(db.get("version", "")))}:
            found.append(f"{db_path} differs from {source_root / SOURCE_DB}")
    return found


def main(argv=None):
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--from", dest="source", type=Path, help="a HelixScreen checkout")
    ap.add_argument("--check", action="store_true")
    ap.add_argument(
        "--refresh-images",
        action="store_true",
        help="render every picture again, for pictures HelixScreen has changed",
    )
    args = ap.parse_args(argv)
    try:
        if args.check:
            found = check(args.source)
            for f in found:
                print(f, file=sys.stderr)
            return 1 if found else 0
        if args.source is None:
            ap.error("--from is required to sync")
        sync(args.source, refresh_images=args.refresh_images)
    except (SyncError, OSError, json.JSONDecodeError, subprocess.CalledProcessError) as e:
        print(e, file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
