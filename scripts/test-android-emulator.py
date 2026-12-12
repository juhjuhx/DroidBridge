#!/usr/bin/env python3
"""Exercise Android's installed APKs and check that an update keeps real received data."""

import argparse
import base64
from contextlib import contextmanager
from hashlib import sha256
import json
import os
from pathlib import Path
import re
import subprocess
from time import monotonic, sleep
from urllib.error import HTTPError, URLError
from urllib.parse import urlsplit
from urllib.request import ProxyHandler, Request, build_opener
from xml.etree import ElementTree

PACKAGE = "com.dropbridge.app"
ACTIVITY = f"{PACKAGE}/.DropBridgeActivity"
ADB = os.environ.get("ADB", "adb")
OPENER = build_opener(ProxyHandler({}))
FIXTURE = "dropbridge-qa-received.bin"
PAYLOAD = bytes(range(256)) * 13
DIGEST = sha256(PAYLOAD).hexdigest()
TUS = {"Tus-Resumable": "1.0.0"}


def adb(*arguments, timeout=25):
    return subprocess.check_output([ADB, *arguments], timeout=timeout)


def shell(*arguments):
    return adb("shell", *arguments).decode().strip()


def until(label, observe, timeout=45):
    deadline = monotonic() + timeout
    while monotonic() < deadline:
        if result := observe():
            return result
        sleep(1)
    raise AssertionError(f"timed out: {label}")


@contextmanager
def forward(remote):
    local = f'tcp:{adb("forward", "tcp:0", remote).decode().strip()}'
    try:
        yield f"http://127.0.0.1:{local.split(':')[1]}"
    finally:
        adb("forward", "--remove", local)


def request(url, method="GET", headers=None, data=None):
    try:
        with OPENER.open(Request(url, data=data, method=method, headers=headers or {}), timeout=5) as reply:
            return reply.status, reply.headers, reply.read()
    except HTTPError as error:
        return error.code, error.headers, error.read()


def discover_webview(debug_url):
    try:
        status, _, body = request(debug_url + "/json/list")
    except (URLError, TimeoutError, ConnectionError):
        return None
    if status != 200:
        return None
    for page in json.loads(body):
        endpoint = urlsplit(page.get("url", ""))
        if endpoint.hostname == "127.0.0.1" and endpoint.port and re.fullmatch(r"token=[0-9a-f]{32}", endpoint.fragment):
            return endpoint


@contextmanager
def launch():
    assert "Status: ok" in shell("am", "start", "-W", "-n", ACTIVITY)
    pid = until("DropBridge process", lambda: shell("pidof", PACKAGE))
    with forward(f"localabstract:webview_devtools_remote_{pid}") as debug:
        endpoint = until("WebView loaded the JNI management URL", lambda: discover_webview(debug))
    headers = {"X-DropBridge-Token": endpoint.fragment.removeprefix("token=")}
    with forward(f"tcp:{endpoint.port}") as management:
        assert request(management + "/api/ready")[0] == 401
        assert request(management + "/api/ready", headers=headers)[0] == 200
        status, _, body = request(management + "/", headers=headers)
        assert status == 200 and b"<title>DropBridge</title>" in body
        yield management, headers


def check_multicast_lifetime(management, headers):
    pid = shell("pidof", PACKAGE)
    def held(expected):
        lines = shell("logcat", "-d", "--pid", pid, "-s", "DropBridgeDiscovery:I")
        states = re.findall(r"foreground multicast held=(true|false)", lines)
        return states and states[-1] == expected

    until("foreground multicast acquisition", lambda: held("true"))
    shell("input", "keyevent", "KEYCODE_HOME")
    until("background multicast release", lambda: held("false"))
    assert request(management + "/api/ready", headers=headers)[0] == 200
    assert "Status: ok" in shell("am", "start", "-W", "-n", ACTIVITY)
    until("foreground multicast reacquisition", lambda: held("true"))
    assert request(management + "/api/ready", headers=headers)[0] == 200
    print("Foreground multicast acquired, released and reacquired on the same runtime", flush=True)


def ui():
    destination = "/data/local/tmp/dropbridge-qa-ui.xml"
    shell("rm", "-f", destination)
    shell("uiautomator", "dump", destination)
    try:
        return list(ElementTree.fromstring(adb("exec-out", "cat", destination)).iter("node"))
    except (ElementTree.ParseError, subprocess.CalledProcessError):
        return []


def visible(label, predicate):
    return until(label, lambda: next((node.attrib for node in ui() if predicate(node.attrib)), None))


def tap(label, predicate):
    attributes = visible(label, predicate)
    x1, y1, x2, y2 = map(int, re.findall(r"\d+", attributes["bounds"]))
    shell("input", "tap", str((x1 + x2) // 2), str((y1 + y2) // 2))


def tap_text(text):
    tap(text, lambda attr: attr.get("text") == text)


def read_received(name):
    return adb("exec-out", "run-as", PACKAGE, "cat", f"files/received/{name}")


def exercise_guest(management, headers):
    status, _, body = request(management + "/api/guest/invite", method="POST", headers=headers)
    assert status in (200, 201)
    invitation = urlsplit(json.loads(body)["tusUrl"])
    with forward(f"tcp:{invitation.port}") as guest:
        def create(name):
            metadata = "filename " + base64.b64encode(name.encode()).decode()
            status, result, body = request(guest + invitation.path, method="POST", data=b"",
                                        headers={**TUS, "Upload-Length": str(len(PAYLOAD)), "Upload-Metadata": metadata})
            assert status == 201, f"Guest creation HTTP {status}: {body.decode(errors='replace')[:128]}"
            return guest + result["Location"]

        def patch(address, contents):
            status, result, _ = request(address, method="PATCH", data=contents, headers={
                **TUS, "Upload-Offset": "0", "Content-Type": "application/offset+octet-stream"})
            assert status == 204 and int(result["Upload-Offset"]) == len(contents)
            return result["Upload-Sha256"]

        assert patch(create(FIXTURE), PAYLOAD) == DIGEST
        assert read_received(FIXTURE) == PAYLOAD
        partial = create("dropbridge-qa-cancel.bin")
        assert patch(partial, PAYLOAD[:127]) is None
        assert request(partial, method="DELETE", headers=TUS)[0] == 204
        assert request(partial, method="HEAD", headers=TUS)[0] == 410
    remaining = shell("run-as", PACKAGE, "ls", "-a", "files/received/.dropbridge-tus")
    assert not any(name.endswith(".part") for name in remaining.splitlines())


def exercise_system_ui(out):
    picker = lambda attr: attr.get("package", "").endswith("documentsui")
    tap_text("選取資料夾")
    visible("Android SAF folder picker", picker)
    shell("input", "keyevent", "KEYCODE_BACK")
    tap_text("匯出收件")
    tap_text(FIXTURE)
    tap_text("系統分享")
    visible("Android Sharesheet", lambda attr: "intentresolver" in attr.get("package", "") or
            "chooser" in attr.get("resource-id", ""))
    (out / "ANDROID_SHARE.png").write_bytes(adb("exec-out", "screencap", "-p"))
    shell("input", "keyevent", "KEYCODE_BACK")
    tap_text("匯出收件")
    tap_text(FIXTURE)
    tap_text("選擇目的地")
    visible("Android SAF export picker", picker)
    tap("DocumentsUI roots", lambda attr: picker(attr) and attr.get("content-desc") == "Show roots")
    tap("Downloads root", lambda attr: picker(attr) and attr.get("text") == "Downloads")
    tap("DocumentsUI Save", lambda attr: picker(attr) and attr.get("text", "").casefold() == "save")

    def exported():
        result = subprocess.run([ADB, "exec-out", "cat", f"/sdcard/Download/{FIXTURE}"],
                                capture_output=True, timeout=5)
        return result.returncode == 0 and result.stdout == PAYLOAD
    until("exported bytes in Downloads", exported)
    assert read_received(FIXTURE) == PAYLOAD
    print("SAF picker and cancel, FileProvider through native Sharesheet, SAF export exact bytes", flush=True)


def version_code():
    listing = shell("dumpsys", "package", PACKAGE)
    return int(re.search(r"versionCode=(\d+)", listing)[1])


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("output", type=Path)
    parser.add_argument("--expected-version", type=int, default=2)
    args = parser.parse_args()
    android = shell("getprop", "ro.build.version.sdk")
    abi = shell("getprop", "ro.product.cpu.abi")
    assert android == "35" and abi == "x86_64"
    assert b"Success" in adb("install", "-g", str(args.output / "DropBridge-x64-upgrade-baseline.apk"), timeout=90)
    assert version_code() == 1
    with launch() as (management, headers):
        exercise_guest(management, headers)
        shell("input", "keyevent", "KEYCODE_HOME")
        assert request(management + "/api/ready", headers=headers)[0] == 200
        assert "Status: ok" in shell("am", "start", "-W", "-n", ACTIVITY)
        assert request(management + "/api/ready", headers=headers)[0] == 200
    print(f"JNI and WebView on API {android} {abi}; background runtime, Guest {DIGEST} and cancellation passed", flush=True)
    previous = 1
    if old := os.environ.get("PREVIOUS_APK"):
        assert b"Success" in adb("install", "-r", old, timeout=90)
        previous = version_code()
        assert 1 < previous < args.expected_version
        with launch() as (_, _):
            assert read_received(FIXTURE) == PAYLOAD
        print(f"Previous Preview {previous} retained Guest SHA256 {DIGEST}", flush=True)
    assert b"Success" in adb("install", "-r", str(args.output / "DropBridge-x64-debug.apk"), timeout=90)
    assert version_code() == args.expected_version > 1
    try:
        with launch() as (management, headers):
            assert read_received(FIXTURE) == PAYLOAD
            check_multicast_lifetime(management, headers)
            print(f"Same-signer version {previous} → {args.expected_version} upgraded in place and retained the received file", flush=True)
            exercise_system_ui(args.output)
            (args.output / "ANDROID_SIMULATOR.png").write_bytes(adb("exec-out", "screencap", "-p"))
    except Exception:
        (args.output / "ANDROID_FAILURE.png").write_bytes(adb("exec-out", "screencap", "-p"))
        raise


if __name__ == "__main__":
    main()
