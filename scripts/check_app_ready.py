#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
"""Refuse to publish a printer list that asks for an installer nobody can update to yet.

usage: check_app_ready.py <manifest.json> <public base URL>

A list whose min_app_version is higher than the live list's needs the live updater manifest
(<base>/installer/app/latest.json) to offer that version or a newer one. Otherwise every
installed app would refuse the new list with nothing to update to. A list that does not raise
min_app_version passes without asking the updater.
"""
import json
import sys
import urllib.error
import urllib.request


def version(text):
    """A dotted version as a tuple of numbers, or None when it is not one."""
    parts = text.split(".")
    if not all(p.isdigit() for p in parts):
        return None
    return tuple(int(p) for p in parts)


def refusal(new_min, live_min, offered):
    """Why publishing must stop, or None. `live_min` is None when no list is live yet,
    and `offered` is None when the updater offers no version."""
    need = version(new_min)
    if need is None:
        return f"min_app_version {new_min!r} is not a dotted version"
    if live_min is not None:
        live = version(live_min)
        if live is not None and need <= live:
            return None
    if offered is None:
        return (
            f"min_app_version {new_min} is above the live list's ({live_min}), "
            "and no installer update is published (latest.json): publish the release first"
        )
    have = version(offered)
    if have is None or have < need:
        return (
            f"min_app_version {new_min} is above the live list's ({live_min}), "
            f"but the published installer update is {offered}: publish the release first"
        )
    return None


def fetch_json(url):
    """The JSON at `url`, or None when the server says it is not there (404)."""
    try:
        with urllib.request.urlopen(url, timeout=30) as r:
            return json.load(r)
    except urllib.error.HTTPError as e:
        if e.code == 404:
            return None
        raise


def main(argv):
    if len(argv) != 3:
        raise SystemExit(__doc__)
    with open(argv[1]) as f:
        new_min = json.load(f)["min_app_version"]
    base = argv[2].rstrip("/")
    live = fetch_json(f"{base}/installer/manifest.json")
    latest = fetch_json(f"{base}/installer/app/latest.json")
    why = refusal(
        new_min,
        live.get("min_app_version") if live else None,
        latest.get("version") if latest else None,
    )
    if why:
        print(f"::error::Not publishing: {why}.")
        return 1
    print(f"min_app_version {new_min}: an installer that reads it is available")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
