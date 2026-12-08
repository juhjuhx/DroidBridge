#!/usr/bin/env bash
set -euo pipefail
out=$1
root=$(cd "$(dirname "$0")/.." && pwd)
work=$(mktemp -d "${RUNNER_TEMP:-${TMPDIR:-/tmp}}/dropbridge-sim.XXXXXX")
udid=$(xcrun simctl list devices available -j | python3 -c '
import json, sys
devices = [device for runtime, items in json.load(sys.stdin)["devices"].items() if "iOS" in runtime
           for device in items if device["isAvailable"] and device["name"].startswith("iPhone")]
ordered = sorted(devices, key=lambda device: (device["name"] != "iPhone 16 Pro", device["state"] != "Booted"))
print(ordered[0]["udid"] if ordered else "")')
trap 'rm -rf "$work"' EXIT
test -n "$udid"
xcrun simctl bootstatus "$udid" -b
xcrun simctl ui "$udid" appearance light
ditto -x -k "$out/DropBridge-iphonesimulator-unsigned.app.zip" "$work"
app="$work/DropBridge.app"
bundle=$(/usr/libexec/PlistBuddy -c 'Print CFBundleIdentifier' "$app/Info.plist")
executable=$(/usr/libexec/PlistBuddy -c 'Print CFBundleExecutable' "$app/Info.plist")
file "$app/$executable" | tee "$out/SIMULATOR_EXECUTABLE.txt"

capture() {
  local label=$1 orientation=$2 expected=$3 container record
  container=$(xcrun simctl get_app_container "$udid" "$bundle" data)
  record="$container/Library/Caches/dropbridge-geometry.json"
  rm -f "$record"
  SIMCTL_CHILD_DROPBRIDGE_QA_GEOMETRY="$orientation" xcrun simctl launch --terminate-running-process \
    "$udid" "$bundle" | tee "$out/$label-launch.txt"
  for _ in $(seq 1 35); do
    if [[ -s "$record" ]]; then break; fi
    sleep 1
  done
  xcrun simctl io "$udid" screenshot "$out/$label.png"
  test -s "$record"
  cp "$record" "$out/$label.json"
  python3 "$root/scripts/verify-ios-geometry.py" "$out/$label.json" "$out/$label.png" "$expected" \
    | tee "$out/$label-measurement.txt"
}

# Compare two installs of the same binary, differing only in the launch-screen key.
control="$work/control/DropBridge.app"
ditto "$app" "$control"
plutil -remove UILaunchScreen "$control/Info.plist"
xcrun simctl install "$udid" "$control"
capture IOS_BASELINE portrait compatibility
xcrun simctl terminate "$udid" "$bundle"
xcrun simctl uninstall "$udid" "$bundle"
xcrun simctl install "$udid" "$app"
capture SIMULATOR portrait portrait

pid=$(awk 'END{print $NF}' "$out/SIMULATOR-launch.txt")
[[ "$pid" =~ ^[0-9]+$ ]]
ps -p "$pid" -o pid=,comm= | tee "$out/SIMULATOR_PROCESS.txt"
for port in $(lsof -nP -a -p "$pid" -iTCP -sTCP:LISTEN -Fn | sed -nE 's/^n127\.0\.0\.1:([0-9]+)$/\1/p'); do
  base="http://127.0.0.1:$port"
  if curl --noproxy '*' --max-time 2 -fsS "$base/" -o "$work/runtime.html" &&
     grep -Fq '<title>DropBridge</title>' "$work/runtime.html"; then
    status=$(curl --noproxy '*' --max-time 2 -sS -o /dev/null -w '%{http_code}' "$base/api/ready")
    test "$status" = 401
    printf '%s\n' 'Embedded Rust served the management page and rejected unauthenticated readiness.' > "$out/SIMULATOR_RUNTIME.txt"
    break
  fi
done
test -s "$out/SIMULATOR_RUNTIME.txt"
xcrun simctl terminate "$udid" "$bundle"

xcrun simctl ui "$udid" content_size accessibility-medium
capture SIMULATOR_LANDSCAPE landscape landscape
xcrun simctl terminate "$udid" "$bundle"
xcrun simctl shutdown "$udid"
