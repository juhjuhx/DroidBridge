#!/usr/bin/env python3
"""Package the verified source manifest with reproducible ZIP metadata."""
from __future__ import annotations

import argparse
import os
import hashlib
import pathlib
import stat
import tempfile
import zipfile

from build_storage import build_environment

ROOT = pathlib.Path(__file__).resolve().parent.parent
MANIFEST = ROOT / "manifests/SOURCE_FILES_SHA256.txt"
NAME = "DropBridge-0.1.0-preview-source.zip"


def add(zf: zipfile.ZipFile, rel: str, data: bytes, executable: bool = False) -> None:
    entry = zipfile.ZipInfo(rel)  # ZIP epoch, independent of local mtimes.
    entry.create_system = 3
    entry.external_attr = (stat.S_IFREG | (0o755 if executable else 0o644)) << 16
    zf.writestr(entry, data, compress_type=zipfile.ZIP_DEFLATED, compresslevel=6)


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("--output", type=pathlib.Path)
    requested = parser.parse_args().output
    if requested:
        requested = requested.resolve()
        os.environ["DROPBRIDGE_OUTPUT_DIR"] = str(requested.parent)
    try:
        build = build_environment(ROOT, "source", "artifacts/releases/0.1.0-preview")
    except (OSError, ValueError) as error:
        parser.exit(1, f"DropBridge source packaging: {error}\n")
    output = pathlib.Path(build["DROPBRIDGE_OUTPUT_DIR"]) / (requested.name if requested else NAME)
    manifest = MANIFEST.read_bytes()
    with tempfile.NamedTemporaryFile(dir=output.parent, delete=False) as temp:
        staging = pathlib.Path(temp.name)
    try:
        with zipfile.ZipFile(staging, "w") as archive:
            for line in manifest.decode().splitlines():
                digest, rel = line.split("  ", 1)
                path = ROOT / rel
                data = path.read_bytes()
                if hashlib.sha256(data).hexdigest() != digest:
                    raise SystemExit(f"source changed after manifest: {rel}")
                add(archive, rel, data, bool(path.stat().st_mode & 0o111))
            add(archive, "manifests/SOURCE_FILES_SHA256.txt", manifest)
            for name in ("SOURCE_TREE_SHA256.txt", "BUILD_ID.txt"):
                add(archive, f"manifests/{name}", (MANIFEST.parent / name).read_bytes())
        staging.chmod(0o644)
        staging.replace(output)
    finally:
        staging.unlink(missing_ok=True)
    print(output)


if __name__ == "__main__":
    main()
