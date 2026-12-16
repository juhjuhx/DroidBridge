#!/usr/bin/env python3
"""Check the checkout's WebUI against a previously verified daemon build."""

import argparse
from contextlib import contextmanager
from hashlib import sha256
import os
from pathlib import Path
import ssl
import subprocess
import tempfile
from time import monotonic, sleep
from urllib.parse import urlsplit

from playwright.sync_api import expect, sync_playwright


ROOT = Path(__file__).resolve().parents[1]
STATIC = {
    "/": ("index.html", "text/html; charset=utf-8"),
    "/app.js": ("app.js", "application/javascript; charset=utf-8"),
    "/style.css": ("style.css", "text/css; charset=utf-8"),
}


def wait_for_endpoint(descriptor, daemon):
    deadline = monotonic() + 20
    while monotonic() < deadline and daemon.poll() is None:
        if descriptor.exists():
            return descriptor.read_text().strip()
        sleep(0.1)
    raise RuntimeError("daemon management endpoint was not available")


def open_management(page, address):
    def serve_checkout(route):
        path, content_type = STATIC[urlsplit(route.request.url).path]
        route.fulfill(path=ROOT / "web" / path, content_type=content_type)

    management = urlsplit(address).netloc
    for path in STATIC:
        page.route(f"http://{management}{path}", serve_checkout)
    page.goto(address, wait_until="domcontentloaded")
    expect(page.locator("#connection")).to_have_text("connected")
    expect(page.locator("#peers")).not_to_have_attribute("aria-busy", "true")


def verify(page, address, width, screenshots):
    open_management(page, address)
    file_action = page.get_by_role("button", name="選擇或拖入檔案（可多選）")
    for scheme in ("light", "dark"):
        page.emulate_media(color_scheme=scheme)
        contrast = file_action.evaluate(r"""element => {
            const luminance = color => {
                const rgb = color.match(/\d+/g).slice(0, 3).map(value => Number(value) / 255);
                const [r, g, b] = rgb.map(v => v <= 0.04045 ? v / 12.92 : ((v + 0.055) / 1.055) ** 2.4);
                return 0.2126 * r + 0.7152 * g + 0.0722 * b;
            };
            const style = getComputedStyle(element);
            const levels = [luminance(style.color), luminance(style.backgroundColor)];
            return (Math.max(...levels) + 0.05) / (Math.min(...levels) + 0.05);
        }""")
        assert contrast >= 4.5, (scheme, contrast)
    page.emulate_media(color_scheme="light")
    for selector, text in [("#transfers", "目前沒有傳輸工作。"), ("#consents", "目前沒有待同意的請求。"),
                           ("#history", "目前沒有傳輸記錄。")]:
        expect(page.locator(selector)).to_have_text(text)

    tabs = page.get_by_role("tab")
    expect(tabs).to_have_count(5)
    geometry = tabs.evaluate_all("elements => elements.map(e => { const r = e.getBoundingClientRect(); return [r.top, r.height]; })")
    rows = len({round(top) for top, _ in geometry})
    assert rows <= (2 if width <= 420 else 1), geometry
    assert all(height >= 44 for _, height in geometry), geometry
    assert page.locator("body").evaluate("el => el.scrollWidth <= window.innerWidth")

    transfer = page.get_by_role("tab", name="傳輸")
    devices = page.get_by_role("tab", name="附近裝置")
    settings = page.get_by_role("tab", name="設定")
    transfer.focus()
    transfer.press("ArrowRight")
    expect(devices).to_be_focused()
    expect(devices).to_have_attribute("aria-selected", "true")
    expect(transfer).to_have_attribute("tabindex", "-1")
    expect(page.get_by_role("tabpanel", name="附近裝置")).to_be_visible()
    devices.press("End")
    expect(settings).to_be_focused()
    settings.press("Tab")
    expect(page.get_by_role("tabpanel", name="設定")).to_be_focused()
    assert page.locator(":root").evaluate("el => el.scrollWidth <= window.innerWidth")
    settings.focus()
    settings.press("Home")
    expect(transfer).to_be_focused()
    expect(page.get_by_role("tabpanel")).to_have_count(1)
    if screenshots:
        screenshots.mkdir(parents=True, exist_ok=True)
        page.screenshot(path=screenshots / f"webui-{width}.png", full_page=True)
    # Isolated DOM regression only. Never submit a fixture to the live daemon.
    page.evaluate("""() => {
      const key = {protocol:'LocalSend', service_instance:'A'.repeat(64),
        interface_id:'lan', address:'192.0.2.1', port:53317, epoch:1};
      const peer = {key, displayName:'客廳 <Mac>', status:'ReadyToOffer', evidence:'Resolved', direction:'SendReceive',
        auth:'PerSessionConsent', contentKinds:['File']};
      const qs = {...peer, key:{...key, protocol:'QuickShare'}};
      const engine = {id:key.service_instance, address:key.address, port:key.port, epoch:2};
      if (capabilityLabel(qs, [engine]) !== 'DISCOVERED_ONLY') throw Error('stale Quick Share generation');
      if (capabilityLabel(qs, [{...engine, epoch:1}]) !== 'READY_TO_SEND') throw Error('live Quick Share generation');
      peer.label = capabilityLabel(peer, []);
      renderTargets([peer, {...peer, direction:'ReceiveOnly'}, {...peer, auth:'None'},
        {...peer, contentKinds:['Text']}, {...peer, label:'DISCOVERED_ONLY'}], []);
    }""")
    target = page.get_by_role("radio")
    expect(target).to_have_count(1)
    expect(page.locator("#send-endpoint")).to_contain_text("客廳 <Mac>")
    expect(page.locator("#send-endpoint mac")).to_have_count(0)
    expect(target).not_to_be_checked()
    send = page.locator("#send-form button")
    expect(send).to_be_disabled()
    target.focus()
    target.press("Space")
    expect(target).to_be_checked()
    expect(send).to_be_disabled()
    page.locator("#send-advanced summary").click()
    page.locator("#send-file").fill("檔案.txt")
    expect(send).to_be_enabled()
    page.locator("#send-advanced summary").click()
    expect(send).to_be_disabled()
    target.focus()
    page.evaluate("renderTargets(readyPeers, [])")
    expect(target).to_be_focused()
    expect(target).to_be_checked()
    assert page.locator("body").evaluate("el => el.scrollWidth <= window.innerWidth")
    page.evaluate("renderTargets(readyPeers.map(p => ({...p,key:{...p.key,epoch:2}})), [])")
    expect(target).not_to_be_checked()
    expect(page.locator("#target-status")).to_contain_text("原目標已失效")
    page.evaluate("renderTargets([], [], true)")
    expect(target).to_have_count(0)
    expect(page.locator("#target-status")).to_contain_text("暫時無法載入")
    if width == 320:
        page.evaluate("location.hash = ''")
        page.reload(wait_until="domcontentloaded")
        expect(page.locator("#transfers")).to_contain_text("暫時無法讀取資料")
        expect(page.locator("#consents")).to_contain_text("暫時無法讀取資料")
    print(f"{width}px: {rows} tab rows, 44px touch targets, keyboard focus and live API passed")


def automatic_target(sender, receiver):
    # Observe the test receiver's certificate independently. Do not supply
    # its address or fingerprint to discovery, the registry or the send API.
    port = receiver.evaluate("async () => (await api('/api/status')).localSendPort")
    pem = ssl.get_server_certificate(("127.0.0.1", port), timeout=3)
    fingerprint = sha256(ssl.PEM_cert_to_DER_cert(pem)).hexdigest().upper()
    target = sender.locator(f'#send-endpoint input[value*="{fingerprint}"]').first
    expect(target).to_be_visible(timeout=12000)
    target.check()
    key = target.evaluate("item => JSON.parse(item.value)")
    assert key["protocol"] == "LocalSend" and key["service_instance"] == fingerprint
    assert key["port"] == port and not key["address"].startswith("127.")
    print(f"Hosted multicast selection, TLS fingerprint matched, port {port}")


def verify_automatic_batch(sender, receiver, received):
    files = {"空檔.txt": b"", "同步-測試.bin": bytes(range(256)) * 71}
    with sender.expect_file_chooser() as chooser:
        sender.locator("#drop-zone").click()
    chooser.value.set_files([{"name": name, "mimeType": "application/octet-stream", "buffer": data}
                             for name, data in files.items()])
    for name in files:
        expect(sender.locator("#selected-files")).to_contain_text(name)
    sender.locator("#send-form button").click()
    remaining = set(files)
    while remaining:
        card = receiver.locator("#consents .card").first
        expect(card).to_be_visible(timeout=12000)
        text = card.inner_text()
        names = [name for name in remaining if name in text]
        assert set(names) == set(files), "one consent must cover the full batch"
        assert all(not (received / name).exists() for name in names)
        card.get_by_role("button", name="接受").click()
        expect(receiver.locator("#consents .card").filter(has_text=names[0])).to_have_count(0)
        for name in names:
            target = received / name
            deadline = monotonic() + 10
            while not target.exists() and monotonic() < deadline:
                sleep(0.1)
            digest = sha256(target.read_bytes()).hexdigest()
            assert digest == sha256(files[name]).hexdigest()
            print(f"Hosted multicast persisted {name}, {len(files[name])} bytes, SHA256 {digest}")
            remaining.remove(name)


def verify_local_transfer(browser, source, destination, received, reverse_received):
    sender = browser.new_page(viewport={"width": 390, "height": 844})
    receiver = browser.new_page()
    try:
        open_management(sender, source)
        open_management(receiver, destination)
        port = receiver.evaluate("async () => (await api('/api/status')).localSendPort")
        assert isinstance(port, int) and port > 0
        # Exercise one actual announcement on return after the observation TTL.
        # Only elapsed background time is simulated. No fake discovery result.
        scans = []
        sender.on("request", lambda req: scans.append(req.method) if urlsplit(req.url).path == "/api/scan" else None)
        sender.evaluate("""() => {
            hiddenAt = Date.now() - 61000;
            document.dispatchEvent(new Event('visibilitychange'));
            document.getElementById('rescan').click();
        }""")
        expect(sender.locator("#target-rescan")).to_be_enabled(timeout=12000)
        assert scans == ["GET"], scans
        automatic_target(sender, receiver)
        automatic_target(receiver, sender)
        # Keep the original selections through two real registry lifetimes.
        # No manual scan, reselection or simulated clock during this interval.
        selected = "#send-endpoint input:checked"
        original = [page.locator(selected).input_value() for page in (sender, receiver)]
        start = monotonic()
        while monotonic() - start < 125:
            sender.wait_for_timeout(5000)
            for page, key in zip((sender, receiver), original):
                assert page.locator(selected).count() == 1
                assert page.locator(selected).input_value() == key
        assert 5 <= len(scans) <= 7, scans
        print("Both automatic selections survived two TTLs", monotonic() - start, len(scans))
        verify_automatic_batch(receiver, sender, reverse_received)
        verify_automatic_batch(sender, receiver, received)
        # Release staged sources via the real picker before the manual regression.
        rows = sender.locator("#selected-files .row")
        for remaining in (1, 0):
            rows.first.get_by_role("button", name="移除").click()
            expect(rows).to_have_count(remaining)
        sender.locator("#nav-devices").click()
        sender.locator("#manual-advanced summary").click()
        sender.locator("#manual-ip").fill("127.0.0.1")
        sender.locator("#manual-port").fill(str(port))
        sender.locator("#manual-form button").click()
        expect(sender.locator("#manual-result")).to_contain_text("probe OK")
        sender.locator("#nav-transfer").click()
        recipient = sender.locator("#send-endpoint label").filter(has_text=f"127.0.0.1:{port}")
        expect(recipient).to_have_count(1)
        recipient.click()
        expect(recipient.get_by_role("radio")).to_be_checked()
        name = "原檔-測試.bin"
        payload = bytes(range(256)) * 259
        with sender.expect_file_chooser() as chooser:
            sender.locator("#drop-zone").click()
        chooser.value.set_files({"name": name, "mimeType": "application/octet-stream", "buffer": payload})
        expect(sender.locator("#selected-files")).to_contain_text(name)
        expect(sender.locator("#send-form button")).to_be_enabled()
        sender.locator("#send-form button").click()
        offer = receiver.locator("#consents .card").filter(has_text=name)
        expect(offer).to_have_count(1, timeout=12000)
        target = received / name
        assert not target.exists()
        offer.get_by_role("button", name="接受").click()
        deadline = monotonic() + 10
        while not target.exists() and monotonic() < deadline:
            sleep(0.1)
        digest = sha256(target.read_bytes()).hexdigest()
        assert digest == sha256(payload).hexdigest()
        print(f"LocalSend manual loopback, two daemons, explicit consent, {len(payload)} bytes, SHA256 {digest}")
    finally:
        receiver.close()
        sender.close()


@contextmanager
def endpoint(args):
    with tempfile.TemporaryDirectory(prefix="dropbridge-webui-") as temporary:
        home = Path(temporary)
        data = home / "Library/Application Support" if os.uname().sysname == "Darwin" else home
        descriptor = data / "DropBridge/runtime/management-url.txt"
        env = {**os.environ, "HOME": str(home), "XDG_DATA_HOME": str(home)}
        with subprocess.Popen([args.daemon.resolve(), "serve", "--port", "0"], env=env,
                              stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL) as daemon:
            try:
                yield wait_for_endpoint(descriptor, daemon), data / "DropBridge/received"
            finally:
                if daemon.poll() is None:
                    daemon.terminate()
                    try:
                        daemon.wait(timeout=5)
                    except subprocess.TimeoutExpired:
                        daemon.kill()


def verify_shutdown_ack(page, address):
    open_management(page, address)
    page.locator("#nav-settings").click()
    page.on("dialog", lambda dialog: dialog.accept())
    button = page.locator("#shutdown")
    page.route("**/api/shutdown", lambda route: route.fulfill(status=503, body="busy"), times=1)
    button.click()
    expect(page.locator("#connection")).to_contain_text("busy")
    expect(button).to_be_enabled()
    # Keep the real daemon alive after ACK to distinguish request from exit.
    page.route("**/api/shutdown", lambda route: route.fulfill(json={"stopping": True}), times=1)
    button.click()
    expect(page.locator("#connection")).to_have_text("正在結束 DropBridge…")
    expect(button).to_be_disabled()
    page.evaluate("refresh()")
    expect(page.locator("#connection")).to_have_text("正在結束 DropBridge…")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("daemon", type=Path)
    parser.add_argument("--chromium", type=Path)
    parser.add_argument("--screenshots", type=Path)
    args = parser.parse_args()
    with endpoint(args) as (address, reverse_received), sync_playwright() as playwright:
        browser = playwright.chromium.launch(executable_path=args.chromium)
        try:
            for width, height in [(320, 700), (390, 844), (848, 390), (1280, 900)]:
                page = browser.new_page(viewport={"width": width, "height": height})
                try:
                    verify(page, address, width, args.screenshots)
                finally:
                    page.close()
            with endpoint(args) as (destination, received):
                verify_local_transfer(browser, address, destination, received, reverse_received)
            verify_shutdown_ack(browser.new_page(), address)
        finally:
            browser.close()


if __name__ == "__main__":
    main()
