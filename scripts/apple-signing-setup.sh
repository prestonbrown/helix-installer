#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Sets up Apple signing for the macOS build, on any computer with OpenSSL and gh. Run it twice, in a
# terminal of your own, because it asks for a password:
#
#   scripts/apple-signing-setup.sh                  makes the key and the request file for Apple
#   scripts/apple-signing-setup.sh FILE.cer         takes Apple's certificate and sets the secrets
#
# The certificate has an end date, printed at the end. To renew, move the folder below aside and run both steps again.
set -euo pipefail

dir=${APPLE_SIGNING_DIR:-$HOME/.config/helix-installer-mac-signing}
repo=prestonbrown/helix-installer
gh=${GH:-gh}
umask 077
mkdir -p "$dir"

if [ $# -eq 0 ]; then
  if [ -e "$dir/developer-id.key" ]; then
    echo "There is already a key in $dir. Keeping it."
  else
    openssl req -new -newkey rsa:2048 -nodes -sha256 -subj "/CN=HelixScreen Installer/C=US" \
      -keyout "$dir/developer-id.key" -out "$dir/developer-id.csr" 2>/dev/null
  fi
  echo "Upload this file to Apple: $dir/developer-id.csr"
  exit 0
fi

[ -f "$dir/developer-id.key" ] || { echo "No key in $dir: run this without a file first." >&2; exit 1; }
work=$(mktemp -d)
trap 'rm -f "$work"/*; rmdir "$work"' EXIT
openssl x509 -inform DER -in "$1" -out "$work/cert.pem" 2>/dev/null || openssl x509 -in "$1" -out "$work/cert.pem"

if [ "$(openssl x509 -in "$work/cert.pem" -noout -pubkey)" != "$(openssl pkey -in "$dir/developer-id.key" -pubout)" ]; then
  echo "This certificate was not made from the request in $dir." >&2
  exit 1
fi
field() { openssl x509 -in "$work/cert.pem" -noout -"$1" -nameopt multiline,utf8 | sed -n "s/^ *$2 *= //p" | head -1; }
identity=$(field subject commonName)
team=$(field subject organizationalUnitName)
case "$identity" in
  "Developer ID Application: "*) ;;
  *) echo "This is \"$identity\", not a \"Developer ID Application\" certificate." >&2; exit 1 ;;
esac
if [ "$(field issuer organizationalUnitName)" != G2 ]; then
  echo "This certificate comes from Apple's old authority, which ends in February 2027. Make a new one with G2 Sub-CA." >&2
  exit 1
fi
curl -fsS -o "$work/ca.cer" "${APPLE_CA_URL:-https://www.apple.com/certificateauthority/DeveloperIDG2CA.cer}"
openssl x509 -inform DER -in "$work/ca.cer" -out "$work/ca.pem"
# -ignore_critical: OpenSSL does not know Apple's own certificate extensions.
openssl verify -ignore_critical -partial_chain -trusted "$work/ca.pem" "$work/cert.pem" >/dev/null

[ -s "$dir/p12.password" ] || openssl rand -hex 24 > "$dir/p12.password"
# -legacy: macOS cannot import the encryption OpenSSL 3 uses by default.
openssl pkcs12 -export -legacy -inkey "$dir/developer-id.key" -in "$work/cert.pem" -certfile "$work/ca.pem" \
  -name "$identity" -passout "file:$dir/p12.password" -out "$dir/developer-id.p12"
cp "$work/cert.pem" "$dir/developer-id.pem"

read -rp "Apple account email: " apple_id
read -rsp "App-specific password (not shown): " app_password
echo
[ -n "$apple_id" ] && [ -n "$app_password" ] || { echo "Both are needed. Nothing was sent to GitHub." >&2; exit 1; }

put() { "$gh" secret set "$1" -R "$repo" > /dev/null && echo "set $1"; }
openssl base64 -A -in "$dir/developer-id.p12" | put APPLE_CERTIFICATE
tr -d '\n' < "$dir/p12.password" | put APPLE_CERTIFICATE_PASSWORD
printf %s "$identity" | put APPLE_SIGNING_IDENTITY
printf %s "$team" | put APPLE_TEAM_ID
printf %s "$apple_id" | put APPLE_ID
printf %s "$app_password" | put APPLE_PASSWORD
echo "Done. The certificate is good until $(openssl x509 -in "$work/cert.pem" -noout -enddate | cut -d= -f2)."
