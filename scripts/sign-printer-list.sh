#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# sign-printer-list.sh --mode publish|dryrun --verifier MANIFEST_LINT
#                      [--pubkey FILE --pq-pubkey FILE] FILE...
#
# Signs each FILE, a manifest.json or printer_database.json, with Ed25519 (minisign), ML-DSA-87
# and SLH-DSA-SHAKE-128f into FILE.<sha256 of FILE>.sig, where the app looks for it: the four
# .minisig lines, then the .pqsig lines. MANIFEST_LINT, the app's own verifier, must accept every
# result, or every signatures file is deleted and this fails.
#
#   publish  Signs with the private keys in MANIFEST_SIGNING_KEY (the minisign .key text),
#            MANIFEST_SIGNING_KEY_PASSWORD (its password, if any), MANIFEST_MLDSA_KEY and
#            MANIFEST_SLHDSA_KEY (PEM text), and checks against the keys compiled into the app, or
#            the ones given. A missing key fails before anything is signed.
#   dryrun   Reads no private key: signs with keys made for this run and checks against them.
#
# The trusted comment names the file and the time it was signed. The app refuses a file signed
# before the copy it already has, so publishing an old list again needs a new signature.

set -euo pipefail

usage() {
    echo "Usage: $0 --mode publish|dryrun --verifier MANIFEST_LINT [--pubkey FILE --pq-pubkey FILE] FILE..." >&2
    exit 2
}
fail() { echo "::error::$*" >&2; exit 1; }

mode="" verifier="" pubkey="" pq_pubkey=""
while [[ $# -gt 0 ]]; do
    case "$1" in
        --mode) mode="${2:-}"; shift 2 || usage ;;
        --verifier) verifier="${2:-}"; shift 2 || usage ;;
        --pubkey) pubkey="${2:-}"; shift 2 || usage ;;
        --pq-pubkey) pq_pubkey="${2:-}"; shift 2 || usage ;;
        -*) usage ;;
        *) break ;;
    esac
done
[[ $# -ge 1 && -n "$verifier" ]] || usage
[[ -n "$pubkey" && -n "$pq_pubkey" ]] || [[ -z "$pubkey$pq_pubkey" ]] || usage
[[ -x "$verifier" ]] || fail "no verifier at $verifier"
for f in "$@"; do
    [[ -f "$f" ]] || fail "no file at $f"
    case "$(basename "$f")" in
        manifest.json|printer_database.json) ;;
        *) fail "$f is neither manifest.json nor printer_database.json" ;;
    esac
done
command -v minisign >/dev/null || fail "minisign is not installed"

# shellcheck source=lib/printer_list_sign.sh
source "$(dirname "$0")/lib/printer_list_sign.sh"
pq_require_openssl

made=()
work=$(mktemp -d)
finish() {
    local status=$?
    rm -rf "$work"
    [[ $status -eq 0 ]] || rm -f "${made[@]}"
}
trap finish EXIT
chmod 700 "$work"

seckey="$work/minisign.key" mldsa="$work/mldsa.pem" slhdsa="$work/slhdsa.pem" password=""
verify_with=()
case "$mode" in
    publish)
        missing=""
        for v in MANIFEST_SIGNING_KEY MANIFEST_MLDSA_KEY MANIFEST_SLHDSA_KEY; do
            [[ -n "${!v:-}" ]] || missing="$missing $v"
        done
        [[ -z "$missing" ]] || fail "not set:$missing. Nothing was signed; see docs/SIGNING.md."
        (umask 077
         printf '%s\n' "$MANIFEST_SIGNING_KEY" > "$seckey"
         printf '%s\n' "$MANIFEST_MLDSA_KEY" > "$mldsa"
         printf '%s\n' "$MANIFEST_SLHDSA_KEY" > "$slhdsa")
        password="${MANIFEST_SIGNING_KEY_PASSWORD:-}"
        [[ -z "$pubkey" ]] || verify_with=(--pubkey "$pubkey" --pq-pubkey "$pq_pubkey")
        ;;
    dryrun)
        [[ -z "$pubkey" ]] || usage
        minisign -G -W -p "$work/minisign.pub" -s "$seckey" >/dev/null
        pq_generate M8 "$mldsa"
        pq_generate S1 "$slhdsa"
        { echo "untrusted comment: dry run"; pq_key_line M8 "$mldsa"; echo
          pq_key_line S1 "$slhdsa"; echo; } > "$work/pq.pub"
        verify_with=(--pubkey "$work/minisign.pub" --pq-pubkey "$work/pq.pub")
        ;;
    *) usage ;;
esac
# No program run from here on is handed a private key in its environment.
unset MANIFEST_SIGNING_KEY MANIFEST_SIGNING_KEY_PASSWORD MANIFEST_MLDSA_KEY MANIFEST_SLHDSA_KEY

signed_at=$(date +%s)
for f in "$@"; do
    sig="$f.$(sha256sum < "$f" | cut -c1-64).sig"
    made+=("$sig")
    comment="file:installer/$(basename "$f") signed:$signed_at"
    if [[ -n "$password" ]]; then
        printf '%s\n' "$password" | minisign -S -H -s "$seckey" -m "$f" -x "$work/minisig" -t "$comment" >/dev/null
    else
        minisign -S -H -s "$seckey" -m "$f" -x "$work/minisig" -t "$comment" </dev/null >/dev/null
    fi
    pq_sign "$f" "$comment" "$mldsa" "$slhdsa" "$work/pqsig"
    cat "$work/minisig" "$work/pqsig" > "$sig"
done
# The verifier is built from this repository and its dependencies: it runs once the keys are gone.
rm -f "$seckey" "$mldsa" "$slhdsa"
for f in "$@"; do
    "$verifier" --verify-list "$f" "${verify_with[@]}" ||
        fail "the app would refuse $f: the signing keys are not the pairs of the public keys it trusts"
done
