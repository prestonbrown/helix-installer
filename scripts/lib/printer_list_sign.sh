#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# What gen-printer-list-keys.sh and sign-printer-list.sh share. pq_sign.sh beside this file is an
# unmodified copy of scripts/lib/pq_sign.sh in the HelixScreen repository; only its context
# string is replaced here, so a printer list signature never verifies as a release list's.

# shellcheck source=lib/pq_sign.sh
source "$(dirname "${BASH_SOURCE[0]}")/pq_sign.sh"
# Read by pq_sign. The app's copy is PRINTER_LIST_CONTEXT in crates/core/src/pq_sig.rs.
# shellcheck disable=SC2034
PQ_CONTEXT="helixscreen-installer-list-v1"
