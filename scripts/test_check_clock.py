#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
"""Tests for check_clock.py: a machine with a wrong clock signs nothing."""
import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import check_clock  # noqa: E402

DATE = "Thu, 24 Dec 2026 02:00:00 GMT"
AT = 1798077600


class Refusal(unittest.TestCase):
    def test_a_clock_within_an_hour_signs(self):
        for off in (-3600, 0, 3600):
            self.assertIsNone(check_clock.refusal(AT + off, DATE), off)

    def test_a_clock_more_than_an_hour_off_either_way_is_refused(self):
        for off in (-3601, 3601):
            self.assertIsNotNone(check_clock.refusal(AT + off, DATE), off)

    def test_an_answer_without_a_usable_date_is_refused(self):
        for date in (None, "", "yesterday"):
            self.assertIsNotNone(check_clock.refusal(AT, date), date)


if __name__ == "__main__":
    unittest.main()
