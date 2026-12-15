#!/usr/bin/env python3
"""Read-only PTC packet / receipt consistency check, not a sandbox or semantic reviewer."""
import argparse
import hashlib
import json
from pathlib import Path, PurePosixPath
import re
import sys

SHA256 = re.compile(r"[0-9a-f]{64}\Z")
SHA1 = re.compile(r"[0-9a-f]{40}\Z")
ID = re.compile(r"[A-Za-z0-9][A-Za-z0-9_.-]*\Z")


def require(condition, message):
    if not condition:
        raise ValueError(message)


def read_json(path):
    def pairs(items):
        result = {}
        for key, value in items:
            require(key not in result, f"duplicate JSON key: {key}")
            result[key] = value
        return result
    return json.loads(path.read_text(encoding="utf-8"), object_pairs_hook=pairs)


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def safe_relative(value, dot=False):
    if dot and value == ".":
        return True
    if not isinstance(value, str) or not value or "\\" in value or ":" in value or "\x00" in value:
        return False
    p = PurePosixPath(value)
    return not p.is_absolute() and all(x not in ("", ".", "..") for x in value.split("/"))


def safe_file(root, relative):
    require(safe_relative(relative), f"unsafe relative path: {relative!r}")
    p = root
    for segment in relative.split("/"):
        p = p / segment
        require(not p.is_symlink(), f"symlink not permitted: {relative}")
    require(p.is_file(), f"file missing: {relative}")
    return p


def file_map(root):
    result = {}
    for p in sorted(root.rglob("*")):
        require(not p.is_symlink(), f"symlink not permitted: {p}")
        if p.is_file():
            name = p.relative_to(root).as_posix()
            require(safe_relative(name), f"unsafe path: {name}")
            result[name] = digest(p)
    return result


def tree_identity(root):
    data = json.dumps(file_map(root), sort_keys=True, separators=(",", ":"), ensure_ascii=False)
    return hashlib.sha256(data.encode("utf-8")).hexdigest()


def load_packet(root):
    require(root.is_dir(), "packet directory missing")
    manifest = read_json(safe_file(root, "manifest.json"))
    require(manifest["schema"] == "ptc-workpack/2.0", "unsupported schema")
    require(ID.fullmatch(manifest["packet_id"]) is not None, "invalid packet ID")
    require(type(manifest["revision"]) is int and manifest["revision"] > 0, "invalid revision")
    require(manifest["status"] in ("READY", "PROBE_ONLY", "BLOCKED"), "invalid packet status")
    require(manifest["mode"] in ("PTC_STRICT", "PTC_GUIDED"), "invalid mode")
    declared = manifest["files"]
    require(isinstance(declared, dict), "manifest files must be object")
    actual = file_map(root)
    actual.pop("manifest.json", None)
    require(actual == declared, "manifest mismatch: missing, altered or undeclared files")
    required = {"START.md", "PROJECT.md", "queue.json", "sources.md"}
    require(required <= set(declared), "required packet files missing")
    baseline = manifest["baseline"]
    if manifest["status"] == "READY":
        if baseline.get("kind") == "source_digest":
            require(SHA256.fullmatch(baseline["identity"]) is not None, "invalid source identity")
            if baseline.get("path"):
                require(safe_relative(baseline["path"]), "invalid baseline path")
                source = root / baseline["path"]
                require(source.is_dir() and tree_identity(source) == baseline["identity"], "source identity mismatch")
        elif baseline.get("kind") == "git":
            require(SHA1.fullmatch(baseline["identity"]) is not None, "invalid Git SHA")
            require(bool(baseline.get("repo")) and bool(baseline.get("branch")) and bool(baseline.get("worktree_evidence")), "incomplete Git baseline")
        else:
            raise ValueError("READY requires verified baseline identity")
    queue = read_json(safe_file(root, "queue.json"))
    require(isinstance(queue, list), "queue must be an array")
    require(queue or manifest["status"] == "BLOCKED", "empty executable queue")
    seen = set()
    for task in queue:
        tid = task["id"]
        require(ID.fullmatch(tid) and tid not in seen, f"invalid or duplicate task ID: {tid}")
        require(task["priority"] in ("P0", "P1", "P2", "P3"), f"{tid}: invalid priority")
        require(isinstance(task["depends_on"], list) and len(set(task["depends_on"])) == len(task["depends_on"]) and set(task["depends_on"]) <= seen, f"{tid}: unknown, cyclic or out-of-order dependency")
        require(isinstance(task["objective"], str) and task["objective"].strip(), f"{tid}: missing objective")
        require(task["instruction"] in declared and task["instruction"].startswith("tasks/"), f"{tid}: missing instruction")
        require(isinstance(task["inputs"], list) and set(task["inputs"]) <= set(declared), f"{tid}: missing input")
        allow = task["write_allowlist"]
        require(isinstance(allow, list) and len(set(allow)) == len(allow) and all(safe_relative(p) and not any(c in p for c in "*?[]") for p in allow), f"{tid}: unsafe write allowlist")
        if manifest["status"] == "PROBE_ONLY":
            require(not allow, f"{tid}: probe must be read-only")
        checks = task["checks"]
        require(isinstance(checks, list) and checks, f"{tid}: missing checks")
        check_ids = set()
        for c in checks:
            cid = c["id"]
            require(ID.fullmatch(cid) and cid not in check_ids, f"{tid}: invalid or duplicate check")
            require(isinstance(c["argv"], list) and c["argv"] and all(isinstance(x, str) and x for x in c["argv"]), f"{tid}/{cid}: invalid argv")
            require(safe_relative(c["cwd"], dot=True), f"{tid}/{cid}: invalid cwd")
            require(type(c["expected_exit"]) is int and isinstance(c["expected"], str) and c["expected"].strip(), f"{tid}/{cid}: invalid expectation")
            require(c["phase"] in ("pre", "post") and type(c["timeout_sec"]) is int and c["timeout_sec"] > 0, f"{tid}/{cid}: invalid phase/timeout")
            check_ids.add(cid)
        require(any(c["phase"] == "post" for c in checks), f"{tid}: missing post verification")
        seen.add(tid)
    if manifest["status"] == "READY":
        require(queue[-1].get("kind") == "FINAL_REGRESSION" and not queue[-1]["write_allowlist"] and set(queue[-1]["depends_on"]) == seen - {queue[-1]["id"]}, "READY requires final read-only regression depending on every preceding task")
    return manifest, queue


def validate_receipt(manifest, queue, receipt_path):
    r = read_json(receipt_path)
    require(r["packet_id"] == manifest["packet_id"] and r["revision"] == manifest["revision"], "receipt packet/revision mismatch")
    require(r["initial_identity"] == manifest["baseline"].get("identity"), "receipt baseline mismatch")
    require(isinstance(r["final_identity"], str) and r["final_identity"].strip(), "missing final identity")
    if manifest["status"] == "READY":
        pattern = SHA1 if manifest["baseline"]["kind"] == "git" else SHA256
        require(pattern.fullmatch(r["final_identity"]) is not None, "invalid final identity")
    tasks = {t["id"]: t for t in queue}
    statuses = {}
    for result in r["task_results"]:
        tid = result["id"]
        require(tid in tasks and tid not in statuses, f"unknown/duplicate receipt task: {tid}")
        task = tasks[tid]
        status = result["status"]
        require(status in ("PASS", "FAIL", "BLOCKED", "NOT_EXECUTED"), f"{tid}: invalid status")
        changed = result["changed_paths"]
        require(isinstance(changed, list) and len(set(changed)) == len(changed) and all(safe_relative(p) for p in changed), f"{tid}: invalid changed paths")
        require(set(changed) <= set(task["write_allowlist"]), f"{tid}: changed paths outside allowlist")
        require(isinstance(result["next_action"], str) and result["next_action"].strip(), f"{tid}: missing next action")
        checks = {c["id"]: c for c in task["checks"]}
        observed = set()
        for c in result["checks"]:
            cid = c["id"]
            require(cid in checks and cid not in observed, f"{tid}: unexpected/duplicate evidence check")
            log = safe_file(receipt_path.parent, c["evidence_path"])
            require(digest(log) == c["evidence_sha256"], f"{tid}/{cid}: evidence hash mismatch")
            require(type(c["exit_code"]) is int and isinstance(c["observed"], str) and c["observed"].strip(), f"{tid}/{cid}: missing observation")
            if status == "PASS":
                require(c["exit_code"] == checks[cid]["expected_exit"], f"{tid}/{cid}: wrong exit code")
                require(c["observed"] == checks[cid]["expected"], f"{tid}/{cid}: claimed observation differs from expectation")
                require(c["observed"] in log.read_text(encoding="utf-8"), f"{tid}/{cid}: expected observation not present in log")
            observed.add(cid)
        if status == "PASS":
            require(all(statuses.get(d) == "PASS" for d in task["depends_on"]), f"{tid}: prerequisite not passed")
            require(observed == set(checks), f"{tid}: incomplete check evidence")
            require(not result.get("blocker"), f"{tid}: PASS has blocker")
        else:
            require(isinstance(result.get("blocker"), str) and result["blocker"].strip(), f"{tid}: missing reason for non-pass")
        statuses[tid] = status
    ready = [t["id"] for t in queue if t["id"] not in statuses and all(statuses.get(d) == "PASS" for d in t["depends_on"])]
    return {"receipt_consistent": True, "passed": sum(s == "PASS" for s in statuses.values()), "total": len(queue), "next_unstarted": ready, "all_task_receipts_pass": bool(queue) and all(statuses.get(t["id"]) == "PASS" for t in queue)}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("packet", type=Path)
    parser.add_argument("--receipt", type=Path)
    args = parser.parse_args()
    try:
        m, q = load_packet(args.packet.resolve())
        result = {"packet_consistent": True, "packet_status": m["status"], "task_count": len(q)}
        if args.receipt:
            result.update(validate_receipt(m, q, args.receipt.resolve()))
        print(json.dumps(result, ensure_ascii=False, indent=2))
    except (ValueError, KeyError, TypeError, OSError, AttributeError) as exc:
        print(f"REJECTED: {exc}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
