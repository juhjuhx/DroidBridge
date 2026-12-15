#!/usr/bin/env python3
# Verify exact base or exact prepared workflow; no filesystem modification.
import hashlib, pathlib, subprocess, sys
root = pathlib.Path(__file__).resolve().parent.parent
path = ".github/workflows/qa-platforms.yml"
base = "015c9bacdb842448e481507d0ae7bb1996e7e5ff"
def git(*args):
    return subprocess.check_output(["git", *args])
assert hashlib.sha256(git("show", base + ":" + path)).hexdigest() == "7bf18f9a270c2e40d725c22adf71693d4b1ec3d293d3b0517ea53fc575074829"
expected = (root / "payload/qa-platforms.yml").read_bytes()
actual = pathlib.Path(path).read_bytes()
if sys.argv[1] == "base":
    assert git("rev-parse", "HEAD").decode().strip() == base
    assert not git("status", "--porcelain")
    assert actual == git("show", base + ":" + path)
    print("BASE_CLEAN_EXACT")
elif sys.argv[1] == "candidate":
    assert actual == expected
    assert git("diff", "--name-only", base).decode().splitlines() == [path]
    subprocess.check_call(["git", "diff", "--check", base])
    print("CI_CANDIDATE_EXACT")
else:
    raise SystemExit(2)
