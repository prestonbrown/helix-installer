#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# gen-printer-list-keys.sh OUT_DIR [PUB_FILE]
#
# Creates the printer list's two post-quantum private keys (ML-DSA-87 and SLH-DSA-SHAKE-128f) in
# OUT_DIR, outside the repository, and writes their public halves to PUB_FILE, by default
# crates/core/src/keys/printer-list-pq.pub, the file the app compiles in. The Ed25519 key is a
# minisign key of its own (docs/SIGNING.md). Needs OpenSSL 3.5 or later; works offline.

set -euo pipefail

[[ $# -eq 1 || $# -eq 2 ]] || { echo "Usage: $0 OUT_DIR [PUB_FILE]" >&2; exit 2; }
repo=$(cd "$(dirname "$0")/.." && pwd)
pub=${2:-$repo/crates/core/src/keys/printer-list-pq.pub}

# shellcheck source=lib/printer_list_sign.sh
source "$repo/scripts/lib/printer_list_sign.sh"
pq_require_openssl

out=$(mkdir -p "$1" && cd "$1" && pwd)
if git -C "$out" rev-parse --is-inside-work-tree >/dev/null 2>&1; then
    echo "error: $out is inside a git repository; private keys never go there" >&2
    exit 1
fi
if [[ -e "$pub" ]] && ! grep -q '^untrusted comment: placeholder' "$pub"; then
    echo "error: $pub already holds keys; refusing to replace them" >&2
    exit 1
fi
mldsa="$out/printer-list-mldsa87.pem"
slhdsa="$out/printer-list-slhdsa-shake-128f.pem"
for f in "$mldsa" "$slhdsa"; do
    [[ ! -e "$f" ]] || { echo "error: $f exists; refusing to replace a key" >&2; exit 1; }
done

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
chmod 700 "$out"
pq_generate M8 "$mldsa"
pq_generate S1 "$slhdsa"
{
    echo "untrusted comment: helixscreen installer printer list post-quantum public keys"
    pq_key_line M8 "$mldsa"; echo
    pq_key_line S1 "$slhdsa"; echo
} > "$work/pub"

# pq_sign verifies each signature it makes, so this proves both keys before anyone uses them.
echo '{}' > "$work/probe.json"
pq_sign "$work/probe.json" probe "$mldsa" "$slhdsa" "$work/probe.json.pqsig"
pq_keys_hold "$work/pub" "$mldsa" "$slhdsa"
cp "$work/pub" "$pub"

cat <<EOF
Private keys, never to be committed:
  $mldsa
  $slhdsa
Public keys, to be committed:
  $pub
Both keys signed and verified a test file.
EOF
