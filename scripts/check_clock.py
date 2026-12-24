#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
"""Refuse to sign a printer list on a machine whose clock is wrong.

usage: check_clock.py <public base URL>

The time of signing goes into the signature, and the app refuses a list signed before the newest
one it has accepted. The clock may be at most an hour off the Date header the server answers with;
an answer without one is a refusal too.
"""
import email.utils
import sys
import time
import urllib.error
import urllib.request

MAX_OFF_SECONDS = 3600


def refusal(now, date_header):
    """Why signing must stop, or None. `now` is this machine's clock in Unix seconds."""
    try:
        server = email.utils.parsedate_to_datetime(date_header).timestamp()
    except (TypeError, ValueError):
        return f"the server gave no usable time (Date: {date_header})"
    off = now - server
    if abs(off) > MAX_OFF_SECONDS:
        return f"this machine's clock is {off:+.0f} seconds off the server's ({date_header})"
    return None


def server_date(url):
    """The Date header of the answer to `url`, whatever its status."""
    request = urllib.request.Request(url, method="HEAD")
    try:
        with urllib.request.urlopen(request, timeout=30) as r:
            return r.headers.get("Date")
    except urllib.error.HTTPError as e:
        return e.headers.get("Date")


def main(argv):
    if len(argv) != 2:
        raise SystemExit(__doc__)
    date = server_date(f"{argv[1].rstrip('/')}/installer/manifest.json")
    why = refusal(time.time(), date)
    if why:
        print(f"::error::Not signing: {why}.")
        return 1
    print(f"The clock agrees with the server's ({date})")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
