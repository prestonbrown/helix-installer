#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# What gen-printer-list-keys.sh and sign-printer-list.sh share. pq_sign.sh beside this file is an
# unmodified copy of scripts/lib/pq_sign.sh in the HelixScreen repository; only its context
# string is replaced here, so a signature for one kind of file never verifies as another's.

# shellcheck source=lib/pq_sign.sh
source "$(dirname "${BASH_SOURCE[0]}")/pq_sign.sh"
# The app's copies are PRINTER_LIST_CONTEXT and APP_UPDATE_CONTEXT in crates/core/src/pq_sig.rs.
LIST_CONTEXT="helixscreen-installer-list-v1"
# shellcheck disable=SC2034
APP_CONTEXT="helixscreen-installer-app-v1"
# Read by pq_sign.
# shellcheck disable=SC2034
PQ_CONTEXT=$LIST_CONTEXT
