#!/usr/bin/env python3
"""Offline, read-only verification of pinned DroidBridge Actions ZIPs. No extraction."""
import argparse
import gzip
import hashlib
import io
import json
import re
import tarfile
import zipfile
from pathlib import Path, PurePosixPath

LIMIT = 2 * 1024**3
HEX = re.compile(r"[0-9a-f]{64}\Z")


def require(ok, msg):
    if not ok:
        raise ValueError(msg)


def digest(stream):
    return hashlib.file_digest(stream, "sha256").hexdigest()


def names(archive):
    members = archive.infolist()
    require(sum(x.file_size for x in members) <= LIMIT, "expanded ZIP exceeds limit")
    seen = set()
    for x in members:
        n = x.filename
        p = PurePosixPath(n)
        require(n and not p.is_absolute() and ".." not in p.parts and "\\" not in n and ":" not in n, "unsafe ZIP name")
        require(n.rstrip("/") not in seen, "duplicate ZIP member")
        seen.add(n.rstrip("/"))
    require(archive.testzip() is None, "ZIP CRC failed")
    return {x.filename: x for x in members if not x.is_dir()}


def verify(path, pin, source_commit):
    require(path.stat().st_size == pin["size_bytes"], "outer ZIP byte size mismatch")
    with path.open("rb") as stream:
        require(digest(stream) == pin["sha256"], "outer ZIP SHA256 mismatch")
    with zipfile.ZipFile(path) as outer:
        files = names(outer)
        for n in ("ARTIFACT_PROVENANCE.json", "SHA256SUMS.txt"):
            require(n in files and files[n].file_size <= 1024**2, "missing/oversize receipt: " + n)
        p = json.loads(outer.read("ARTIFACT_PROVENANCE.json"))
        require(p["commit"] == source_commit and p["target"] == pin["target"], "provenance commit or target mismatch")
        require(p["run"] == pin["run"], "provenance run mismatch")
        require(p["signing"] == pin["signing"], "provenance signing label mismatch")
        require(HEX.fullmatch(p["source_tree_sha256"]) is not None, "invalid source digest")
        declared = p["artifacts"]
        require(isinstance(declared, list) and declared, "empty provenance artifacts")
        seen = set()
        sums = []
        nested = []
        for item in declared:
            n = item["file"]
            require(n and PurePosixPath(n).name == n and n not in seen and n in files, "invalid declared artifact filename")
            seen.add(n)
            require(HEX.fullmatch(item["sha256"]) is not None, "invalid declared digest")
            require(item["bytes"] > 0 and files[n].file_size == item["bytes"], "declared byte size mismatch")
            with outer.open(n) as stream:
                require(digest(stream) == item["sha256"], "declared payload SHA256 mismatch: " + n)
            sums.append(f'{item["sha256"]}  {n}\n')
            if n.lower().endswith((".zip", ".apk", ".ipa")):
                with zipfile.ZipFile(io.BytesIO(outer.read(n))) as archive:
                    names(archive)
                nested.append(n)
            elif n.lower().endswith(".tar.gz"):
                with outer.open(n) as compressed, gzip.GzipFile(fileobj=compressed) as gz:
                    total = 0
                    with tarfile.open(fileobj=gz, mode="r|") as tar:
                        for member in tar:
                            total += max(0, member.size)
                            require(total <= LIMIT, "expanded tar exceeds limit")
                            if member.isfile():
                                with tar.extractfile(member) as stream:
                                    while stream.read(1024**2):
                                        pass
                    while gz.read(1024**2):
                        pass
                nested.append(n)
        require(set(pin["required_files"]).issubset(seen), "required package missing from provenance")
        # ci-receipt.py uses text-mode write_text: Windows emits CRLF.
        # Normalize CRLF only; preserve exact digest, separator, order, filename
        # and final newline. Bare CR, extra lines and other changes fail.
        require(outer.read("SHA256SUMS.txt").replace(b"\r\n", b"\n") == "".join(sums).encode("ascii"), "SHA256SUMS differs from provenance")
        return {"artifact_id": pin["artifact_id"], "target": pin["target"], "sha256": pin["sha256"], "source_tree_sha256": p["source_tree_sha256"], "payloads_verified": len(seen), "nested_archives_checked": nested, "signing_label": p["signing"], "cryptographic_signature_independently_verified": False}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("manifest", type=Path)
    parser.add_argument("zip_dir", type=Path)
    parser.add_argument("--source-digest", required=True, help="independently calculated exact-source digest")
    args = parser.parse_args()
    manifest = json.loads(args.manifest.read_text())
    require(HEX.fullmatch(args.source_digest) is not None, "invalid independently calculated source digest")
    pins = manifest["artifacts"]
    require(len(pins) == 7 and len({p["artifact_id"] for p in pins}) == 7 and len({p["target"] for p in pins}) == 7, "expected seven distinct target pins")
    results = []
    for pin in pins:
        r = verify(args.zip_dir / f'{pin["artifact_id"]}.zip', pin, manifest["commit"])
        require(r["source_tree_sha256"] == args.source_digest, "independent source digest mismatch")
        results.append(r)
    print(json.dumps({"status": "ARTIFACT_BYTES_AND_PROVENANCE_PASS", "commit": manifest["commit"], "results": results, "signature_gate": "PENDING_INDEPENDENT_PLATFORM_TOOLS", "physical_gate": "NOT_EXECUTED"}, indent=2))


if __name__ == "__main__":
    main()
