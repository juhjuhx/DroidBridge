#!/usr/bin/env python3
"""Exercise desktop startup and authenticated shutdown in a disposable profile."""
import argparse
import base64
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import time
from urllib.parse import urlsplit
from urllib.error import HTTPError
from urllib.request import build_opener, ProxyHandler, Request


def guest_parts(inbox):
    return [*inbox.glob(".dropbridge-tus/*.part"), *inbox.glob(".dbpart-*")]


def exercise_guest(opener, address, headers, root, previous_path):
    with opener.open(Request(address + "/api/guest/invite", headers=headers, method="POST"), timeout=4) as response:
        location = urlsplit(json.load(response)["tusUrl"])
    base = f"http://127.0.0.1:{location.port}"
    tus = {"Tus-Resumable": "1.0.0"}
    if previous_path:
        try:
            opener.open(Request(base + previous_path, headers=tus, method="HEAD"), timeout=3).close()
        except HTTPError as error:
            assert error.code in (401, 403, 404, 410)
        else:
            raise AssertionError("old Guest grant survived restart")
    name = "跨程序.bin"
    payload = bytes(range(256)) * 13
    inbox = root / "received"
    if previous_path:
        assert (inbox / name).read_bytes() == payload
        assert not guest_parts(inbox), "stale Guest partial survived process restart"
        assert not list(inbox.rglob("*.part"))
    def create(filename):
        metadata = "filename " + base64.b64encode(filename.encode()).decode()
        creation = {**tus, "Upload-Length": str(len(payload)), "Upload-Metadata": metadata}
        with opener.open(Request(base + location.path, headers=creation, method="POST", data=b""), timeout=4) as response:
            assert response.status == 201
            return response.headers["Location"]
    def append(path, data):
        patch = {**tus, "Content-Type": "application/offset+octet-stream", "Upload-Offset": "0"}
        with opener.open(Request(base + path, headers=patch, method="PATCH", data=data), timeout=4) as response:
            assert response.status == 204 and int(response.headers["Upload-Offset"]) == len(data)
            return response.headers.get("Upload-Sha256")
    target = name if not previous_path else "重啟後.bin"
    assert append(create(target), payload) == hashlib.sha256(payload).hexdigest()
    assert (inbox / target).read_bytes() == payload
    unfinished = create("未完成.bin")
    assert append(unfinished, payload[:127]) is None
    with opener.open(Request(base + unfinished, headers=tus, method="HEAD"), timeout=3) as response:
        assert response.headers["Upload-Offset"] == "127"
    parts = guest_parts(inbox)
    assert len(parts) == 1 and parts[0].stat().st_size == 127
    return unfinished


def exercise(binary, profile, guest_restart=False, guest_crash=False):
    env = {**os.environ, "HOME": str(profile), "APPDATA": str(profile),
           "XDG_DATA_HOME": str(profile)}
    base = profile / "Library/Application Support" if sys.platform == "darwin" else profile
    root = base / "DropBridge"
    descriptor = root / "runtime/management-url.txt"
    descriptor.parent.mkdir(parents=True)
    descriptor.write_text("stale")
    opener = build_opener(ProxyHandler({}))
    previous_token = None
    previous_guest = None
    for attempt in range(2):
        started = time.monotonic()
        with subprocess.Popen([binary, "serve", "--port", "0"], env=env,
                              stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL) as proc:
            try:
                deadline = time.monotonic() + 20
                while time.monotonic() < deadline:
                    if proc.poll() is not None:
                        raise RuntimeError(f"daemon exited with {proc.returncode}")
                    value = descriptor.read_text() if descriptor.exists() else ""
                    match = re.fullmatch(r"(http://127\.0\.0\.1:\d+)/#token=([0-9a-f]{32})", value)
                    if match and match.group(2) != previous_token:
                        break
                    time.sleep(0.05)
                else:
                    raise TimeoutError("runtime descriptor")
                address, token = match.groups()
                assert token != previous_token
                if os.name == "posix":
                    assert descriptor.stat().st_mode & 0o077 == 0
                assert not (root / "received/management-url.txt").exists()
                headers = {"X-DropBridge-Token": token}
                try:
                    opener.open(Request(address + "/api/ready", headers={
                        "X-DropBridge-Token": previous_token or "invalid"}), timeout=3).close()
                except HTTPError as error:
                    assert error.code in (401, 403)
                else:
                    raise AssertionError("invalid token accepted")
                with opener.open(Request(address + "/api/ready", headers=headers), timeout=2) as response:
                    assert response.status == 200
                ready_seconds = time.monotonic() - started
                with opener.open(Request(address + "/api/status", headers=headers), timeout=4) as response:
                    assert json.load(response)["product"] == "DropBridge"
                if guest_restart or guest_crash:
                    previous_guest = exercise_guest(opener, address, headers, root, previous_guest)
                if guest_crash and attempt == 0:
                    proc.kill()
                    assert proc.wait(timeout=10) != 0
                    parts = guest_parts(root / "received")
                    assert len(parts) == 1 and parts[0].read_bytes() == bytes(range(127))
                    print("Guest crash: killed daemon with completed file and 127 pending bytes", flush=True)
                    previous_token = token
                    continue
                with opener.open(Request(address + "/api/shutdown", headers=headers, method="POST"), timeout=4):
                    pass
                assert proc.wait(timeout=10) == 0
                assert not descriptor.exists()
                if guest_restart or guest_crash:
                    assert not guest_parts(root / "received")
                    assert not list((root / "received").rglob("*.part"))
                    assert not (root / "received/未完成.bin").exists()
                    print(f"Guest round {attempt + 1}: verified 3328 final bytes; 127-byte partial removed at shutdown")
                previous_token = token
                print(f"round {attempt + 1}: ready in {ready_seconds:.2f}s, authenticated, stopped")
            finally:
                if proc.poll() is None:
                    proc.kill()


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("binary", type=Path)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--guest-restart", action="store_true")
    mode.add_argument("--guest-crash", action="store_true")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="DropBridge 測試 ") as directory:
        exercise(args.binary.resolve(), Path(directory), args.guest_restart, args.guest_crash)
