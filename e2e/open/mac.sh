#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# mac.sh guard APP   what closing does while a printer is part-way changed (a debug build)
# mac.sh real APP    the app people download opens, and Cmd+Q ends it when nothing is under way
# Screenshots go to out/.
set -uo pipefail
here=$(cd "$(dirname "$0")" && pwd); mode=$1 app=$2; bin=$(ls "$app"/Contents/MacOS/* | head -1); name=$(basename "$bin")
mkdir -p out; bad=0
shot() { screencapture -x "out/$mode-$1.png"; }
ui() { osascript "$here/mac.applescript" "$name" "$@"; }
key() { osascript -e "tell application \"System Events\" to tell process \"$name\" to set frontmost to true" -e "tell application \"System Events\" to keystroke $1"; }
alive() { pgrep -x "$name" >/dev/null || pgrep -f "$bin" >/dev/null; }
expect() { # WHAT yes|no
  local is=no; alive && is=yes
  if [ "$is" = "$2" ]; then echo "PASS $1: running=$is"; else echo "FAIL $1: running=$is, expected $2"; bad=1; fi
}
limit() { perl -e 'alarm 60; exec @ARGV' "$@"; }
gone() { for _ in $(seq 20); do alive || return; sleep 0.5; done; }

if [ "$mode" = guard ]; then
  python3 "$here/fake_printer.py" & fake=$!
  start() {
    HELIX_INSTALLER_MANIFEST=$here/list/manifest.json HELIX_INSTALLER_PUBKEY=$here/list/dev.pub \
      HELIX_INSTALLER_PQ_PUBKEY=$here/list/dev-pq.pub "$bin" & sleep 8
    alive || { echo "FAIL the app did not start"; exit 1; }
  }
  begin() {
    ui click "isn't listed" || { shot stuck; ui text; exit 1; }
    sleep 1; key '"127.0.0.1"'; key return; sleep 3; shot "$1-card"
    ui click "Install Helix" || { shot stuck; ui text; exit 1; }
    sleep 4; shot "$1-under-way"; ui text
  }
  asked() { sleep 2; shot "$1"; ui text | grep -q "isn't finished" && echo "PASS $1 asks first" || { echo "FAIL $1 does not ask"; bad=1; }; }
  start; begin first
  key '"q" using command down'; asked cmd-q; expect "after Cmd+Q" yes
  ui click "Keep it open"; sleep 1; expect "after Keep it open" yes
  key '"w" using command down'; asked cmd-w; expect "after Cmd+W" yes
  ui click "Close anyway"; gone; expect "after Close anyway" no
  # What Quit in the Dock sends. Reported, not judged.
  rm -rf "$HOME/Library/Application Support/org.helixscreen.installer"
  start; begin second
  osascript -e "tell application \"$app\" to quit" & sleep 4; shot dock-quit
  alive && echo "NOTE Dock quit: the app stays open" || echo "NOTE Dock quit: the app ended at once"
  pkill -f "$bin"; kill "$fake"
else
  codesign -dv "$app" 2>&1 | grep -E 'Signature|Authority|Identifier'; spctl -a -vv "$app" 2>&1 | head -3
  # On a marked app `open` returns only once the first-launch question is answered.
  open "$app" & opener=$!
  asks='tell application "System Events" to tell process "CoreServicesUIAgent"'
  sleep 12; shot first
  echo "--- first-launch question"
  limit osascript -e "$asks to return value of static texts of window 1"
  limit osascript -e "$asks to return name of buttons of window 1"
  if limit osascript -e "$asks to click button \"Open\" of window 1"; then echo "PASS the first-launch question offers Open"
  else echo "FAIL no Open button to click"; bad=1; limit osascript -e "$asks to return entire contents"; fi
  sleep 12; shot answered
  if kill -0 "$opener" 2>/dev/null; then echo "FAIL macOS still holds the app back"; bad=1; kill "$opener"; fi
  expect "opens" yes; shot open; limit osascript "$here/mac.applescript" "$name" text
  key '"q" using command down'; gone; expect "Cmd+Q with nothing under way" no
fi
exit $bad
