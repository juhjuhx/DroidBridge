#!/usr/bin/env python3
"""Write source and artifact identities after a hosted build and its checks."""
import argparse
import hashlib
import json
import os
import shutil
import subprocess
import sys
from pathlib import Path

root = Path(__file__).resolve().parent.parent
parser = argparse.ArgumentParser()
parser.add_argument("output", type=Path)
parser.add_argument("target")
parser.add_argument("signing")
parser.add_argument("verification")
parser.add_argument("files", nargs="+")
args = parser.parse_args()

artifacts = []
for name in args.files:
    if Path(name).name != name:
        parser.error(f"expected a filename: {name}")
    path = args.output / name
    with path.open("rb") as stream:
        digest = hashlib.file_digest(stream, "sha256").hexdigest()
    if not path.stat().st_size:
        parser.error(f"empty artifact: {name}")
    artifacts.append({"file": name, "sha256": digest, "bytes": path.stat().st_size})

def command(*args):
    return subprocess.check_output(args, cwd=root, text=True).strip()

commit = command("git", "rev-parse", "HEAD")
assert commit == os.environ["GITHUB_SHA"]
source = command(sys.executable, "scripts/source_sha.py", "--print-only")
receipt = {
    "commit": commit,
    "source_tree_sha256": source,
    "target": args.target,
    "signing": args.signing,
    "verification": args.verification,
    "rustc": command("rustc", "--version"),
    "run": f"https://github.com/{os.environ['GITHUB_REPOSITORY']}/actions/runs/{os.environ['GITHUB_RUN_ID']}",
    "artifacts": artifacts,
}
(args.output / "ARTIFACT_PROVENANCE.json").write_text(json.dumps(receipt, indent=2) + "\n", encoding="utf8")
(args.output / "SHA256SUMS.txt").write_text(
    "".join(f"{item['sha256']}  {item['file']}\n" for item in artifacts), encoding="ascii"
)
for name in ("LICENSE", "THIRD_PARTY_NOTICES.md"):
    shutil.copyfile(root / name, args.output / name)
shutil.copytree(root / "docs/licenses", args.output / "licenses")
