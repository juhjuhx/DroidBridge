#!/bin/sh
# Pinned dependency bootstrap for the distributed source archive. Never overwrite existing source.
set -eu
ROOT=$(cd "$(dirname "$0")/.." && pwd)
cd "$ROOT"
fetch() {
  name=$1; owner=$2; sha=$3; required=$4
  dest="third_party/$name"
  if [ -f "$dest/$required" ]; then echo "present: $dest/$required (existing source untouched)"; return; fi
  if [ -e "$dest" ]; then echo "Incomplete existing $dest; resolve manually" >&2; return 1; fi
  mkdir -p third_party
  temp=$(mktemp -d "$ROOT/third_party/.bootstrap.XXXXXX")
  trap 'rm -rf "$temp"' EXIT HUP INT TERM
  curl --fail --location --retry 2 "https://codeload.github.com/$owner/$name/tar.gz/$sha" -o "$temp/source.tgz"
  mkdir "$temp/unpacked"
  # The upstream changelog is a symlink to app assets. It is not a build input,
  # and omitting it keeps checkout bytes consistent on Windows runners.
  tar -xzf "$temp/source.tgz" -C "$temp/unpacked" --strip-components=1 --exclude "$name-$sha/CHANGELOG.md"
  test -f "$temp/unpacked/$required"
  patch -s -d "$temp/unpacked" -p1 -i "$ROOT/scripts/upstream/$name.patch"
  (cd "$temp/unpacked" && "${PYTHON:-python3}" - "$ROOT/scripts/upstream/$name.sha256" <<'PY'
import hashlib
from pathlib import Path
import sys

for line in Path(sys.argv[1]).read_text().splitlines():
    digest, name = line.split("  ", 1)
    if hashlib.sha256(Path(name).read_bytes()).hexdigest() != digest:
        sys.exit(f"Upstream checksum mismatch: {name}")
PY
  )
  mv "$temp/unpacked" "$dest"
  rm -rf "$temp"
  trap - EXIT HUP INT TERM
}
fetch localsend localsend 44f48f18a5503c43873570ff489d27ff1983e198 packages/core/Cargo.toml
# Cargo.lock pins the optional Quick Share engine to its exact upstream revision.
