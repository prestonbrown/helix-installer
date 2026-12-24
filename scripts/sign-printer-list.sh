#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# sign-printer-list.sh --mode publish|dryrun --verifier MANIFEST_LINT
#                      [--pubkey FILE --pq-pubkey FILE] [--app-bundles LIST] [FILE...]
#
# Signs with the printer list keys: each FILE, a manifest.json or printer_database.json, and each
# bundle of the app in LIST, whose lines are "<version> <target> <kind> <path>"
# (scripts/updater_manifest.py prints them). Each gets an Ed25519 (minisign), an ML-DSA-87 and an
# SLH-DSA-SHAKE-128f signature in <file>.<sha256 of the file>.sig, where the app looks for it: the
# four .minisig lines, then the .pqsig lines. MANIFEST_LINT, the app's own verifier, must accept
# every result, or every signatures file is deleted and this fails.
#
#   publish  Signs with the private keys in MANIFEST_SIGNING_KEY (the minisign .key text),
#            MANIFEST_SIGNING_KEY_PASSWORD (its password, if any), MANIFEST_MLDSA_KEY and
#            MANIFEST_SLHDSA_KEY (PEM text), and checks against the keys compiled into the app, or
#            the ones given. A missing key fails before anything is signed.
#   dryrun   Reads no private key: signs with keys made for this run and checks against them.
#
# The trusted comment names the file, for a bundle its version, target and kind too, and the time
# it was signed. The app refuses a list signed before the copy it already has, so publishing an old list again needs a new signature.

set -euo pipefail

usage() {
    echo "Usage: $0 --mode publish|dryrun --verifier MANIFEST_LINT [--pubkey FILE --pq-pubkey FILE] [--app-bundles LIST] [FILE...]" >&2
    exit 2
}
fail() { echo "::error::$*" >&2; exit 1; }

mode="" verifier="" pubkey="" pq_pubkey="" app_bundles=""
while [[ $# -gt 0 ]]; do
    case "$1" in
        --mode) mode="${2:-}"; shift 2 || usage ;;
        --verifier) verifier="${2:-}"; shift 2 || usage ;;
        --pubkey) pubkey="${2:-}"; shift 2 || usage ;;
        --pq-pubkey) pq_pubkey="${2:-}"; shift 2 || usage ;;
        --app-bundles) app_bundles="${2:-}"; shift 2 || usage ;;
        -*) usage ;;
        *) break ;;
    esac
done
[[ $# -ge 1 || -n "$app_bundles" ]] && [[ -n "$verifier" ]] || usage
[[ -n "$pubkey" && -n "$pq_pubkey" ]] || [[ -z "$pubkey$pq_pubkey" ]] || usage
[[ -x "$verifier" ]] || fail "no verifier at $verifier"
# One entry per file: its path, what its trusted comment says it is, and, for a bundle, the
# version, target and kind the verifier is asked about.
files=() subjects=() bundles=()
for f in "$@"; do
    [[ -f "$f" ]] || fail "no file at $f"
    case "$(basename "$f")" in
        manifest.json|printer_database.json) ;;
        *) fail "$f is neither manifest.json nor printer_database.json" ;;
    esac
    files+=("$f") subjects+=("file:installer/$(basename "$f")") bundles+=("")
done
if [[ -n "$app_bundles" ]]; then
    [[ -s "$app_bundles" ]] || fail "no app bundles listed in $app_bundles"
    while read -r version target kind f || [[ -n "$version" ]]; do
        [[ -n "$f" && -f "$f" ]] || fail "no app bundle at '$f' ($app_bundles)"
        files+=("$f") bundles+=("$version $target $kind")
        subjects+=("file:installer/app version:$version target:$target kind:$kind")
    done < "$app_bundles"
fi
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
for i in "${!files[@]}"; do
    f=${files[i]}
    sig="$f.$(sha256sum < "$f" | cut -c1-64).sig"
    made+=("$sig")
    comment="${subjects[i]} signed:$signed_at"
    # shellcheck disable=SC2034
    if [[ -n "${bundles[i]}" ]]; then PQ_CONTEXT=$APP_CONTEXT; else PQ_CONTEXT=$LIST_CONTEXT; fi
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
for i in "${!files[@]}"; do
    f=${files[i]} check=(--verify-list "${files[i]}")
    if [[ -n "${bundles[i]}" ]]; then
        read -r version target kind <<< "${bundles[i]}"
        check=(--verify-app "$f" "$version" "$target" "$kind")
    fi
    "$verifier" "${check[@]}" "${verify_with[@]}" ||
        fail "the app would refuse $f. If its signature is at fault, the signing keys are not the pairs of the public keys the app trusts"
done
