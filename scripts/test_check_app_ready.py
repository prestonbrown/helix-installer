#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
"""Tests for check_app_ready.py: a list that needs a newer installer waits for that installer."""
import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import check_app_ready as car  # noqa: E402


class Refusal(unittest.TestCase):
    def test_a_list_that_keeps_the_minimum_needs_no_update(self):
        self.assertIsNone(car.refusal("0.1.0", "0.1.0", None))

    def test_a_raised_minimum_with_no_update_published_is_refused(self):
        self.assertIn("publish the release first", car.refusal("0.2.0", "0.1.0", None))

    def test_a_raised_minimum_waits_for_an_update_at_least_that_new(self):
        self.assertIsNotNone(car.refusal("0.2.0", "0.1.0", "0.1.9"))
        self.assertIsNone(car.refusal("0.2.0", "0.1.0", "0.2.0"))
        self.assertIsNone(car.refusal("0.2.0", "0.1.0", "0.10.0"))

    def test_a_first_list_ever_counts_as_raising_the_minimum(self):
        self.assertIsNotNone(car.refusal("0.2.0", None, None))
        self.assertIsNone(car.refusal("0.2.0", None, "0.2.0"))

    def test_a_version_that_is_not_dotted_numbers_is_refused(self):
        self.assertIsNotNone(car.refusal("0.2", "0.1.0", "0.2.0-beta"))
        self.assertIsNotNone(car.refusal("two", "0.1.0", "0.2.0"))


if __name__ == "__main__":
    unittest.main()
